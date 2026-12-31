//! Changing a repository for the Git pane (HDIR-329, `docs/git.md` §5):
//! stage and unstage; the others have files of their own. git runs here as in the user's shell, with hooks and
//! filters, and only after what they are was said yes to
//! ([`crate::git_write`]). Everything blocks: for a worker.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::git::{self, Item, Section, Status};
use crate::git_clone;
use crate::git_commit::{self, Place};
use crate::git_discard;
use crate::git_fetch;
use crate::git_push;
use crate::git_run::{Reader, Repo, Stop, Trouble, WIDE};
use crate::git_stash;
use crate::git_switch;
use crate::git_trust::Seal;
use crate::git_write::{self, Consent};
use crate::gitstat::{self, RunError};
use crate::i18n::t;
use crate::platform::{os_bytes, os_from_bytes};
use crate::temp_copy;
use crate::trash::TrashBackend;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// See [`Order::commit`]; it has no items.
    Commit,
    Stage,
    Unstage,
    /// See [`Order::to`]; it has no items.
    Switch,
    /// See [`Order::stash`]; it has no items.
    Stash,
    /// Put files back as they are in the index: what is there goes to the
    /// trash.
    Discard,
    /// See [`Order::push`]; it has no items.
    Push,
    /// See [`Order::fetch`].
    Fetch,
    /// See [`Order::merge`].
    Merge,
    /// See [`Order::clone`]; there is no repository yet.
    Clone,
}

/// A file as it was when the list was read, or where a link led: another
/// content since then is not what the user saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    size: u64,
    modified: Option<SystemTime>,
    link: Option<PathBuf>,
}

impl Stamp {
    /// Of the file `path` of the repository, itself when it is a link.
    pub fn of(top: &Path, path: &OsStr) -> Option<Stamp> {
        let at = git::on_disk(top, path)?;
        let meta = std::fs::symlink_metadata(&at).ok()?;
        (!meta.is_dir()).then(|| Stamp {
            size: meta.len(),
            modified: meta.modified().ok(),
            link: std::fs::read_link(&at).ok(),
        })
    }
}

/// The files of a folder that is not tracked, as they were told to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub path: OsString,
    pub files: Vec<OsString>,
}

/// What the user asked for, as the list showed it then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Order {
    pub verb: Verb,
    pub items: Vec<(Item, Option<Stamp>)>,
    /// Submodules that were in the group and are left out.
    pub skipped: usize,
    /// The list was cut: a group has more files than were shown.
    pub partial: bool,
    /// The folders the user said yes to.
    pub folders: Vec<Folder>,
    /// So many files that are not downloaded may be, said the user.
    pub downloads: usize,
    /// What the user said yes to run just now, to be written down: git's
    /// folder, and the seal.
    pub run: Option<(PathBuf, Seal)>,
    /// What the user said yes to for this once.
    pub once: Option<Seal>,
    /// What to commit; with [`Verb::Commit`] and without this, what the form
    /// is to show is read.
    pub commit: Option<git_commit::Commit>,
    /// Which branch, with [`Verb::Switch`].
    pub to: Option<git_switch::To>,
    /// What to do with [`Verb::Stash`].
    pub stash: Option<git_stash::Act>,
    /// What the user said may go, for [`Verb::Discard`].
    pub discard: Option<git_discard::Plan>,
    /// Where to, and what the user said may go, with [`Verb::Push`].
    pub push: Option<git_push::Push>,
    /// Where from, with [`Verb::Fetch`].
    pub fetch: Option<git_fetch::Fetch>,
    /// What the user said yes to just now, to be written down.
    pub share: Option<git_fetch::Share>,
    /// What to go on to, with [`Verb::Merge`].
    pub merge: Option<git_fetch::Merge>,
    /// What to get and where to, with [`Verb::Clone`].
    pub clone: Option<git_clone::Wanted>,
}

impl Order {
    /// Where git runs, for an order that may need a terminal.
    pub(crate) fn set_place(&mut self, place: Place) {
        if let Some(commit) = self.commit.as_mut() {
            commit.place = place;
        }
        if let Some(push) = self.push.as_mut() {
            push.place = place;
        }
        if let Some(fetch) = self.fetch.as_mut() {
            fetch.place = place;
        }
        if let Some(clone) = self.clone.as_mut() {
            clone.place = place;
        }
    }

    /// git ran where nobody could answer it.
    pub(crate) fn was_alone(&self) -> bool {
        let push = self.push.as_ref().map(|p| p.place);
        let place = push.or(self.fetch.as_ref().map(|f| f.place));
        let place = place.or(self.clone.as_ref().map(|c| c.place));
        place == Some(Place::NoTerminal)
    }

    pub fn commit(commit: Option<git_commit::Commit>) -> Order {
        Order {
            commit,
            ..Order::of(Verb::Commit)
        }
    }

    /// One without anything to do it to.
    pub(crate) fn of(verb: Verb) -> Order {
        Order {
            verb,
            items: Vec::new(),
            skipped: 0,
            partial: false,
            folders: Vec::new(),
            downloads: 0,
            run: None,
            once: None,
            commit: None,
            to: None,
            stash: None,
            discard: None,
            push: None,
            fetch: None,
            share: None,
            merge: None,
            clone: None,
        }
    }
}

/// How it ended. Nothing was written unless it is `Done`, `Committed`,
/// `Switched`, `Stashed`, `Discarded`, `Pushed`, `Fetched`, `Merged`,
/// `Cloned`, `Failed` or `Stopped`.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    /// So many files.
    Done(usize),
    /// The form for a commit may open, with this.
    Form(Box<git_commit::Ready>),
    /// The commit gets a signature, and may be made in the terminal; or a
    /// push, which may ask for a password.
    Sign,
    Committed(Box<git_commit::Made>),
    Switched(Box<git_switch::Switched>),
    Stashed(Box<git_stash::Stashed>),
    Discarded(Box<git_discard::Discarded>),
    /// Ask whether all of this may go to the trash.
    AskDiscard(Box<git_discard::Plan>),
    /// Ask which of these remotes.
    AskRemote(Vec<String>),
    /// Ask whether to fetch from another computer that learns who the user is.
    AskShare(Box<git_fetch::Share>),
    /// Ask whether this may be pushed.
    AskPush(Box<git_push::Plan>),
    Pushed(Box<git_push::Pushed>),
    Fetched(Box<git_fetch::Fetched>),
    Merged(Box<git_fetch::Merged>),
    Cloned(Box<git_clone::Cloned>),
    /// Ask whether this may run.
    AskRun(Box<Consent>),
    /// Ask whether all of these are meant.
    AskFolders(Vec<Folder>),
    /// Ask whether so many files may be downloaded.
    AskDownload(usize),
    /// These are not as the list showed them.
    Moved(Vec<String>),
    /// hdir does not do that: why.
    Refused(String),
    /// Another git is at work, or was: its lock, and how old that is.
    Locked(PathBuf, Option<Duration>),
    /// `record`: what may be kept of it on the disk, where nothing that a
    /// hook or a filter wrote is to be.
    Failed {
        why: String,
        said: Vec<String>,
        record: String,
    },
    Trouble(Trouble),
    /// `lock`: git left it behind.
    Stopped {
        lock: Option<PathBuf>,
    },
}

/// Runs a program on a terminal other than hdir's own, and waits for it: with
/// these in its environment, and without those. `None`: it was broken off.
pub type OnTerminal = dyn Fn(Vec<OsString>, &[(OsString, OsString)], &[&str]) -> Result<Option<i32>, String>
    + Send
    + Sync;

/// What the screen and the worker tell each other.
#[derive(Default)]
pub struct Progress {
    pub stop: AtomicBool,
    /// hdir ends now: what was asked to stop has no more time.
    pub kill: AtomicBool,
    /// Asked right before git gets the terminal; false: not any more.
    pub ready: Option<Box<dyn Fn() -> bool + Send + Sync>>,
    /// The terminal that git gets, where hdir has none to leave.
    pub terminal: Option<Arc<OnTerminal>>,
    /// The last line that git or a hook wrote.
    line: Mutex<String>,
    /// What waits for the Finder (a discard's files go to the trash). A stop
    /// alone does not end that.
    pub finder: Arc<crate::trash::Watch>,
}

impl Progress {
    pub fn line(&self) -> String {
        let line = self.line.lock().unwrap_or_else(PoisonError::into_inner);
        line.clone()
    }

    fn say(&self, line: String) {
        *self.line.lock().unwrap_or_else(PoisonError::into_inner) = line;
    }
}

/// Which seals the user said yes to before.
pub type Allowed<'a> = &'a dyn Fn(&Seal) -> bool;

/// Runs git to change a repository.
pub struct Writer {
    /// `None`: a test build, which starts no git by itself.
    program: Option<fn() -> Option<PathBuf>>,
    envs: Vec<(OsString, OsString)>,
    /// How long git may tidy up after it was asked to stop.
    grace: Duration,
    /// Where the files are that git gets, or writes for hdir.
    pub(crate) temp: PathBuf,
    /// Where discarded files go. `None`: nothing is discarded.
    pub(crate) trash: Option<Arc<dyn TrashBackend>>,
}

impl Writer {
    pub fn with_trash(&self, trash: Arc<dyn TrashBackend>) -> Writer {
        Writer {
            program: self.program,
            envs: self.envs.clone(),
            grace: self.grace,
            temp: self.temp.clone(),
            trash: Some(trash),
        }
    }

    pub fn system() -> Writer {
        Writer {
            program: Some(gitstat::git_program),
            envs: Vec::new(),
            grace: Duration::from_secs(5),
            temp: std::env::temp_dir(),
            trash: None,
        }
    }

    /// One that finds no git.
    pub fn none() -> Writer {
        Writer {
            program: None,
            envs: Vec::new(),
            grace: Duration::ZERO,
            temp: std::env::temp_dir(),
            trash: None,
        }
    }

    /// The real git without the user's settings.
    #[cfg(test)]
    pub fn alone(grace: Duration) -> Writer {
        let mut envs = gitstat::testgit::alone();
        // (tests read what it says)
        envs.push(("LC_ALL".into(), "C".into()));
        // (as in a shell: no worker may hand it on)
        envs.push(("GPG_TTY".into(), "here".into()));
        // (empty: git does not go on to an `SSH_ASKPASS`, which opens a window)
        envs.push(("GIT_ASKPASS".into(), "".into()));
        envs.push(("no_proxy".into(), "*".into()));
        // (whatever who runs the tests has set)
        envs.push(("GIT_TERMINAL_PROMPT".into(), "1".into()));
        // git of Apple asks the user's keychain for a login, and tells it of
        // one, whatever GIT_CONFIG_SYSTEM says
        envs.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
        Writer {
            envs,
            grace,
            ..Writer::system()
        }
    }

    /// The same with its files in `temp`.
    #[cfg(test)]
    pub fn with_temp(mut self, temp: &Path) -> Writer {
        self.temp = temp.to_path_buf();
        self
    }

    /// The same with this in the environment of git.
    #[cfg(test)]
    pub fn with_env(mut self, name: &str, value: impl Into<OsString>) -> Writer {
        self.envs.push((name.into(), value.into()));
        self
    }

    /// Do what `order` says in the repository that `open` opens, if all is
    /// as the user saw it. Looks at everything anew, last at what would run.
    pub fn carry_out(
        &self,
        reader: &Reader,
        open: &dyn Fn(Stop) -> Result<Repo, Trouble>,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
    ) -> End {
        let stop = || progress.stop.load(Ordering::SeqCst);
        match self.try_to(reader, open, order, allowed, progress, &stop) {
            Err(Trouble::Stopped) => End::Stopped { lock: None },
            Err(why) => End::Trouble(why),
            Ok(end) => end,
        }
    }

    fn try_to(
        &self,
        reader: &Reader,
        open: &dyn Fn(Stop) -> Result<Repo, Trouble>,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        if let Some(wanted) = &order.clone {
            return self.try_clone_of(reader, wanted, allowed, progress, stop);
        }
        let repo = open(stop)?;
        match order.verb {
            Verb::Commit => {
                return self.try_commit(reader, &repo, order, allowed, progress, stop);
            }
            Verb::Switch => {
                return self.try_switch(reader, &repo, order, allowed, progress, stop);
            }
            Verb::Stash => {
                return self.try_stash(reader, &repo, order, allowed, progress, stop);
            }
            Verb::Discard => {
                return self.try_discard(reader, &repo, order, allowed, progress, stop);
            }
            Verb::Push => {
                return self.try_push(reader, &repo, order, allowed, progress, stop);
            }
            Verb::Fetch => {
                return self.try_fetch(reader, &repo, order, allowed, progress, stop);
            }
            Verb::Merge => {
                return self.try_merge(reader, &repo, order, allowed, progress, stop);
            }
            Verb::Clone => return Ok(End::Refused("?".into())),
            Verb::Stage | Verb::Unstage => {}
        }
        let (status, left_out) = reader.status(&repo, stop)?;
        let moved = moved(order, &status, &repo.top);
        if !moved.is_empty() {
            return Ok(End::Moved(moved));
        }
        if let Some(why) = refused(order, &status, &repo.top) {
            return Ok(End::Refused(why));
        }
        let mut paths = Vec::new();
        let mut unasked = Vec::new();
        for (item, _) in &order.items {
            if !item.folder {
                paths.push(item.change.path.clone());
                continue;
            }
            let folder = match folder(reader, &repo, &item.change.path, stop)? {
                Ok(folder) => folder,
                Err(end) => return Ok(end),
            };
            if order.folders.contains(&folder) {
                paths.extend(folder.files);
            } else {
                unasked.push(folder);
            }
        }
        if !unasked.is_empty() {
            return Ok(End::AskFolders(unasked));
        }
        let away = match order.verb {
            Verb::Stage => reader.away(&repo, &paths, stop)?,
            // it reads every file whose time changed, not only these
            _ => left_out,
        };
        if away > order.downloads {
            return Ok(End::AskDownload(away));
        }
        let (consent, commands) = git_write::judge(reader, &repo, stop)?;
        if let Some(consent) = consent
            && !allowed(&consent.seal)
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let lock = repo.own.join("index.lock");
        if let Some(end) = locked(&lock) {
            return Ok(end);
        }
        let list = pathspecs(&paths, &self.temp)
            .map_err(|e| Trouble::Failed(crate::tr!("임시 파일: {e}", "temporary file: {e}")))?;
        let args = write_args(&repo.top, order.verb, &list);
        let ran = self.run(&args, progress)?;
        Ok(if ran.code == Some(0) {
            End::Done(paths.len())
        } else {
            not_done(&lock, ran, &commands)
        })
    }

    /// Run git with the terminal, which hdir has left (or `progress` has one
    /// for it), and wait for it. What it writes is seen there and not kept.
    pub(crate) fn run_in_terminal(
        &self,
        args: &[OsString],
        progress: &Progress,
    ) -> Result<Ran, RunError> {
        self.in_terminal(args, progress, false)
    }

    /// [`Writer::run_in_terminal`]; `keep` what it writes to its standard
    /// output, which is not seen then.
    pub(crate) fn in_terminal(
        &self,
        args: &[OsString],
        progress: &Progress,
        keep: bool,
    ) -> Result<Ran, RunError> {
        let git = (self.program.and_then(|find| find())).ok_or(RunError::Missing)?;
        if progress.ready.as_ref().is_some_and(|ready| !ready()) {
            return Ok(Ran {
                code: None,
                said: Vec::new(),
                stopped: true,
                started: false,
            });
        }
        if let Some(terminal) = &progress.terminal {
            let argv = std::iter::once(git.into_os_string()).chain(args.iter().cloned());
            return self.on_terminal(argv.collect(), &**terminal, keep);
        }
        let mut cmd = std::process::Command::new(git);
        cmd.args(args).envs(self.envs.iter().map(|(k, v)| (k, v)));
        for name in gitstat::LEAD_ELSEWHERE {
            cmd.env_remove(name);
        }
        if keep {
            cmd.stdout(std::process::Stdio::piped());
        }
        let not_started = |e: std::io::Error| match e.kind() {
            std::io::ErrorKind::NotFound => RunError::Missing,
            _ => RunError::NotStarted(e.to_string()),
        };
        let mut child = cmd.spawn().map_err(not_started)?;
        let (tx, rx) = mpsc::sync_channel(16);
        if let Some(out) = child.stdout.take() {
            listen(out, tx);
        } else {
            drop(tx);
        }
        let mut said = Vec::new();
        let ended = loop {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(chunk) => self::keep(&mut said, &chunk),
                Err(RecvTimeoutError::Disconnected) => break child.wait().map_err(not_started)?,
                Err(RecvTimeoutError::Timeout) => {}
            }
            if let Some(ended) = child.try_wait().map_err(not_started)? {
                // (what a hook left running may hold the pipe for good)
                let end = Instant::now() + Duration::from_secs(5);
                while let left @ 1.. = end.saturating_duration_since(Instant::now()).as_millis() {
                    let left = Duration::from_millis(left as u64);
                    let Ok(chunk) = rx.recv_timeout(left) else {
                        break;
                    };
                    self::keep(&mut said, &chunk);
                }
                break ended;
            }
        };
        Ok(Ran {
            code: ended.code(),
            said,
            stopped: broken_off(ended.code()),
            started: true,
        })
    }

    /// [`Writer::in_terminal`] on `terminal`, whose output is one: what is to
    /// be kept goes by way of a file.
    fn on_terminal(
        &self,
        argv: Vec<OsString>,
        terminal: &OnTerminal,
        keep: bool,
    ) -> Result<Ran, RunError> {
        let mut set = self.envs.clone();
        let mut file = None;
        let argv = match keep {
            true => {
                let new = temp_copy::file(temp_copy::GIT, &self.temp, b"");
                let new = file.insert(new.map_err(|e| RunError::NotStarted(e.to_string()))?);
                into_file(argv, new, &mut set).ok_or_else(|| {
                    let why = t(
                        "명령에 cmd.exe로 넘길 수 없는 글자가 있음",
                        "a character in the command cannot be given to cmd.exe",
                    );
                    RunError::NotStarted(why.into())
                })?
            }
            false => argv,
        };
        let code = terminal(argv, &set, &gitstat::LEAD_ELSEWHERE).map_err(RunError::NotStarted)?;
        let mut said = Vec::new();
        let file = file.as_deref();
        if let Some(mut file) = file.and_then(|file| std::fs::File::open(file).ok()) {
            let mut part = [0; 8192];
            while let Ok(n @ 1..) = std::io::Read::read(&mut file, &mut part) {
                self::keep(&mut said, &part[..n]);
            }
        }
        Ok(Ran {
            code,
            said,
            stopped: broken_off(code),
            started: true,
        })
    }

    /// Run git until it ends, or is asked to stop: then it may tidy up (kill
    /// it and `index.lock` stays) for a while. There is no other limit, a
    /// hook may run tests.
    pub(crate) fn run(&self, args: &[OsString], progress: &Progress) -> Result<Ran, RunError> {
        self.run_with(args, &[], progress)
    }

    /// [`Writer::run`] with these in the environment.
    pub(crate) fn run_with(
        &self,
        args: &[OsString],
        envs: &[(&str, &str)],
        progress: &Progress,
    ) -> Result<Ran, RunError> {
        use std::process::{Command, Stdio};
        let git = self
            .program
            .and_then(|find| find())
            .ok_or(RunError::Missing)?;
        let mut cmd = Command::new(git);
        cmd.args(args)
            .envs(self.envs.iter().map(|(k, v)| (k, v)))
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(envs.iter().copied())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for name in gitstat::LEAD_ELSEWHERE {
            cmd.env_remove(name);
        }
        // (gpg would ask there, over the screen)
        cmd.env_remove("GPG_TTY");
        // a session of its own: no hook writes over the screen by way of
        // `/dev/tty`, and the terminal's signals do not reach it
        #[cfg(unix)]
        // SAFETY: `setsid` may be called between fork and exec, and nothing
        // else is done there.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut cmd, || {
                libc::setsid();
                Ok(())
            });
        }
        #[cfg(windows)]
        {
            // no console window for git or a hook
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => RunError::Missing,
            _ => RunError::NotStarted(e.to_string()),
        })?;
        #[cfg(windows)]
        let job = crate::preview_hook::contain_running(&child);
        // (a full one holds up who writes faster than it is read)
        let (tx, rx) = mpsc::sync_channel(16);
        listen(child.stdout.take().expect("stdout is piped"), tx.clone());
        listen(child.stderr.take().expect("stderr is piped"), tx);
        let mut said = Vec::new();
        let (mut asked, mut killed) = (None::<Instant>, false);
        let (mut ended, mut quiet, mut eof) = (None, None::<Instant>, false);
        loop {
            match rx.recv_timeout(Duration::from_millis(10)) {
                Ok(chunk) => {
                    keep(&mut said, &chunk);
                    if let Some(line) = said_last(&said) {
                        progress.say(line);
                    }
                    quiet = None;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    eof = true;
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            if ended.is_none() {
                match child.try_wait() {
                    Ok(Some(status)) => ended = Some((status.code(), now)),
                    Ok(None) => {}
                    Err(e) => return Err(RunError::NotStarted(e.to_string())),
                }
            }
            if let Some(at) = asked {
                // (a hook may go on when git itself has ended)
                let over = now >= at + self.grace || progress.kill.load(Ordering::SeqCst);
                if !killed && over {
                    end_now(&mut child);
                    killed = true;
                }
            } else if ended.is_none() && progress.stop.load(Ordering::SeqCst) {
                asked = Some(now);
                ask_to_end(&mut child);
            }
            if let Some((code, at)) = ended {
                if asked.is_some() && !killed && any_left(&child) {
                    continue;
                }
                // what a hook left running keeps the pipe, and is let go on
                // (why it failed is worth a longer wait: on a busy computer
                // the threads that read come late, and one that is asked to
                // stop only now has a reason to tell too)
                let failed = code != Some(0) && asked.is_none();
                let hurry = progress.stop.load(Ordering::SeqCst);
                let most = Duration::from_secs(if failed && !hurry { 5 } else { 1 });
                let since = *quiet.get_or_insert(now);
                let quiet = now >= since + Duration::from_millis(200);
                let kill = progress.kill.load(Ordering::SeqCst);
                if eof || kill || !failed && quiet || now >= at + most {
                    break;
                }
            }
        }
        #[cfg(windows)]
        if let Some(job) = job {
            job.release();
        }
        Ok(Ran {
            code: ended.and_then(|(code, _)| code),
            said,
            stopped: asked.is_some(),
            started: true,
        })
    }
}

#[cfg(test)]
impl Ran {
    pub(crate) fn ended(code: Option<i32>, said: &str, stopped: bool) -> Ran {
        Ran {
            code,
            said: said.into(),
            stopped,
            started: true,
        }
    }
}

/// How a git ended that did not do what it was to.
pub(crate) fn not_done(lock: &Path, ran: Ran, commands: &git_write::Commands) -> End {
    if ran.stopped {
        let left = lock.symlink_metadata().is_ok();
        return End::Stopped {
            lock: left.then(|| lock.to_path_buf()),
        };
    }
    locked(lock).unwrap_or_else(|| failed(ran, commands))
}

/// [`not_done`] of a git that was not stopped and needs no lock.
pub(crate) fn failed(ran: Ran, commands: &git_write::Commands) -> End {
    let code = crate::git_run::reason_in(b"", ran.code);
    match commands.hidden_in(&String::from_utf8_lossy(&ran.said)) {
        Ok(text) => {
            let own = crate::git_run::told_in(&text).filter(|_| commands.only_git);
            End::Failed {
                why: crate::git_run::reason_in(text.as_bytes(), ran.code),
                said: said(text.as_bytes()),
                record: own.unwrap_or(code),
            }
        }
        // it is not known what to hide
        Err(why) => End::Failed {
            why: code.clone(),
            said: vec![crate::tr!(
                "git의 출력은 비밀이 있을 수 있어 숨김: {}",
                "What git said is hidden, it may hold a secret: {}",
                why.text()
            )],
            record: code,
        },
    }
}

/// By a Ctrl-C there (the last is what Windows says), or a signal.
fn broken_off(code: Option<i32>) -> bool {
    matches!(code, None | Some(130 | -1_073_741_510))
}

/// `argv` with its standard output in `file`; the rest of it stays on the
/// terminal. `None`: it cannot be said.
#[cfg(not(windows))]
fn into_file(
    argv: Vec<OsString>,
    file: &Path,
    _: &mut Vec<(OsString, OsString)>,
) -> Option<Vec<OsString>> {
    let line = "file=$1; shift; exec \"$@\" >\"$file\"";
    let mut whole = ["/bin/sh", "-c", line, "sh"].map(OsString::from).to_vec();
    whole.push(file.into());
    whole.extend(argv);
    Some(whole)
}

/// cmd.exe has no way to quote a `%`: it takes every word, and the quotes
/// around it, from a variable, and does not look for more in what it put in.
#[cfg(windows)]
fn into_file(
    mut argv: Vec<OsString>,
    file: &Path,
    set: &mut Vec<(OsString, OsString)>,
) -> Option<Vec<OsString>> {
    argv.push(file.into());
    let last = argv.len() - 1;
    let mut line = String::new();
    for (i, word) in argv.into_iter().enumerate() {
        // (one at the end would take the quote after it along)
        let text = word.to_str()?;
        if text.contains(['"', '\n', '\r', '\0']) || text.ends_with('\\') || text.is_empty() {
            return None;
        }
        let out = if i == last { ">" } else { "" };
        line += &format!("{out}%HDIR_Q%%HDIR_{i}%%HDIR_Q% ");
        set.push((format!("HDIR_{i}").into(), word));
    }
    set.push(("HDIR_Q".into(), "\"".into()));
    // (by its whole path: no folder is searched for one)
    let cmd = std::env::var_os("ComSpec").unwrap_or_else(|| {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Path::new(&root).join("System32\\cmd.exe").into()
    });
    let cmd = [cmd, "/D".into(), "/V:OFF".into(), "/S".into(), "/C".into()];
    Some(cmd.into_iter().chain([line.trim_end().into()]).collect())
}

pub(crate) struct Ran {
    pub(crate) code: Option<i32>,
    /// The end of what it wrote.
    said: Vec<u8>,
    pub(crate) stopped: bool,
    /// git ran at all: it was not stopped before that.
    pub(crate) started: bool,
}

/// (the second line of the warning about line ends in git before 2.37)
fn harmless(line: &str) -> bool {
    let ends = "The file will have its original line endings in your working directory";
    line.starts_with("warning: ") || line.starts_with(ends)
}

impl Ran {
    pub(crate) fn text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.said)
    }

    /// Put the second of each in place of the first.
    pub(crate) fn hide(&mut self, secrets: &[(String, String)]) {
        self.said = crate::git_push::without(self.text().into_owned(), secrets).into_bytes();
    }

    pub(crate) fn rewrite(&mut self, how: fn(&str) -> String) {
        self.said = how(&self.text()).into_bytes();
    }

    /// Leave out the lines with `what` in them.
    pub(crate) fn forget(&mut self, what: &str) {
        let text = self.text().into_owned();
        if text.contains(what) {
            let kept: Vec<&str> = text.lines().filter(|l| !l.contains(what)).collect();
            self.said = kept.join("\n").into_bytes();
        }
    }

    /// Did git say something that is no mere warning? `only_git`: nobody
    /// else can have written it.
    pub(crate) fn tells(&self, only_git: bool) -> bool {
        let text = String::from_utf8_lossy(&self.said);
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        crate::git_run::told_in(&text).is_some() || only_git && lines.any(|l| !harmless(l))
    }
}

#[cfg(unix)]
fn signal(child: &std::process::Child, signal: libc::c_int) {
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: plain syscall. The group was made for the child, and its id
        // is not given to another as long as any of the group is there. That
        // was so within the last turn of the loop (`any_left`).
        unsafe {
            libc::kill(-pid, signal);
        }
    }
}

/// Does anything git started still run, after git itself ended?
#[cfg(unix)]
fn any_left(child: &std::process::Child) -> bool {
    // SAFETY: as in `signal`; the signal 0 only asks.
    libc::pid_t::try_from(child.id()).is_ok_and(|pid| unsafe { libc::kill(-pid, 0) == 0 })
}

/// (All of it was ended at once.)
#[cfg(not(unix))]
fn any_left(_: &std::process::Child) -> bool {
    false
}

fn ask_to_end(child: &mut std::process::Child) {
    #[cfg(unix)]
    signal(child, libc::SIGTERM);
    // (Windows has no way to ask)
    #[cfg(not(unix))]
    end_now(child);
}

fn end_now(child: &mut std::process::Child) {
    #[cfg(unix)]
    signal(child, libc::SIGKILL);
    #[cfg(not(unix))]
    crate::preview_hook::kill_pids(&[child.id()]);
    let _ = child.kill();
}

/// Send what comes from `pipe`, on a thread that nobody waits for.
fn listen(mut pipe: impl std::io::Read + Send + 'static, tx: mpsc::SyncSender<Vec<u8>>) {
    std::thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
}

/// How much of what git says is kept: the end, where it says why.
const SAID: usize = 64 * 1024;

fn keep(said: &mut Vec<u8>, chunk: &[u8]) {
    said.extend_from_slice(chunk);
    if said.len() > SAID {
        said.drain(..said.len() - SAID);
    }
}

fn shown(text: &str) -> String {
    crate::compare_view::sanitize_upto(text, 200)
}

/// The lines, for the failure box.
fn said(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let lines = text.split(['\n', '\r']).map(str::trim_end);
    let mut lines: Vec<String> = lines.filter(|l| !l.is_empty()).map(shown).collect();
    let most = 100;
    lines.drain(..lines.len().saturating_sub(most));
    lines
}

fn said_last(bytes: &[u8]) -> Option<String> {
    let end = &bytes[bytes.len().saturating_sub(2048)..];
    let text = String::from_utf8_lossy(end);
    let mut lines = text.rsplit(['\n', '\r']).map(str::trim);
    lines.find(|l| !l.is_empty()).map(shown)
}

/// The lock of another git, or one left behind. hdir never deletes it.
pub(crate) fn locked(lock: &Path) -> Option<End> {
    let meta = lock.symlink_metadata().ok()?;
    let age = meta.modified().ok().and_then(|at| at.elapsed().ok());
    Some(End::Locked(lock.to_path_buf(), age))
}

/// `git add` or `git reset` for the paths in the file `list`. (`restore
/// --staged` fails before the first commit.)
fn write_args(top: &Path, verb: Verb, list: &Path) -> Vec<OsString> {
    let mut from = OsString::from("--pathspec-from-file=");
    from.push(list);
    let mut args = vec!["-C".into(), top.into()];
    match verb {
        Verb::Stage => args.push("add".into()),
        // (the others have arguments of their own)
        _ => args.extend(["reset", "-q"].map(OsString::from)),
    }
    args.extend([from, "--pathspec-file-nul".into()]);
    args
}

/// A file with `paths`, each as itself whatever is in its name. (Not with
/// `--literal-pathspecs`: that would reach the git commands of a hook.)
fn pathspecs(paths: &[OsString], temp: &Path) -> std::io::Result<temp_copy::PrivateFile> {
    let mut text = Vec::new();
    for path in paths {
        text.extend_from_slice(b":(top,literal)");
        text.extend_from_slice(&os_bytes(path));
        text.push(0);
    }
    temp_copy::file(temp_copy::GIT, temp, &text)
}

pub(crate) fn said_too_much() -> String {
    t(
        "파일이 너무 많아 다 보여 줄 수 없습니다. 터미널에서 하세요",
        "too many files to show: use a terminal",
    )
    .into()
}

pub(crate) fn name(path: &OsStr) -> String {
    shown(&path.to_string_lossy())
}

/// What of `order` is not as it was on the screen.
pub(crate) fn moved(order: &Order, now: &Status, top: &Path) -> Vec<String> {
    let key = |i: &Item| (i.section as u8, os_bytes(&i.change.path).into_owned());
    let there: HashMap<_, _> = now.items.iter().map(|i| (key(i), i)).collect();
    let same = |(item, stamp): &&(Item, Option<Stamp>)| {
        there.get(&key(item)) == Some(&item)
            && (order.verb == Verb::Unstage || *stamp == Stamp::of(top, &item.change.path))
    };
    let other = order.items.iter().filter(|seen| !same(seen));
    other.map(|(item, _)| name(&item.change.path)).collect()
}

/// The folders that `path`, as git writes it, is in.
fn folders(path: &[u8]) -> impl Iterator<Item = &[u8]> {
    let ends = path.iter().enumerate().filter(|(_, b)| **b == b'/');
    ends.map(move |(i, _)| &path[..i])
}

/// Why hdir does not do `order` at all.
pub(crate) fn refused(order: &Order, now: &Status, top: &Path) -> Option<String> {
    let section = match order.verb {
        Verb::Stage | Verb::Discard => Section::Changed,
        _ => Section::Staged,
    };
    let of = |i: &&Item| i.section == section;
    let chosen = order.items.iter().map(|(i, _)| i).filter(of);
    let chosen: HashSet<_> = chosen.map(|i| os_bytes(&i.change.path)).collect();
    // the changed files that were not chosen, and what lies above them
    let others = now
        .items
        .iter()
        .filter(of)
        .map(|i| os_bytes(&i.change.path));
    let others: HashSet<_> = others.filter(|path| !chosen.contains(path)).collect();
    let above: HashSet<&[u8]> = others.iter().flat_map(|path| folders(path)).collect();
    for (item, _) in &order.items {
        let why = match order.verb {
            Verb::Discard => git_discard::refusal(item),
            _ => refusal(item),
        };
        if why.is_some() {
            return why;
        }
        // git takes the path of a file that is a folder now for all in it.
        // Of the new files there the status says nothing.
        let on_disk = || {
            let at = git::on_disk(top, &item.change.path);
            at.is_some_and(|at| at.symlink_metadata().is_ok_and(|m| m.is_dir()))
        };
        // And a file in place of a folder takes the files of that out, as any
        // of these does the file. (Not one that only leaves the index.)
        let leaves = order.verb == Verb::Unstage && item.change.letter == 'A';
        let path = os_bytes(&item.change.path);
        let swapped = above.contains(&*path)
            || !leaves && folders(&path).any(|folder| others.contains(folder))
            || !of(&item) && others.contains(&*path);
        if swapped || order.verb != Verb::Unstage && !item.folder && on_disk() {
            return Some(crate::tr!(
                "{}에서 파일과 폴더가 서로 바뀌었습니다. 폴더 안의 파일도 함께 처리되니 터미널에서 하세요",
                "{} was a file and is a folder now, or the other way: the files of the folder would go with it. Use a terminal",
                name(&item.change.path)
            ));
        }
    }
    None
}

/// Why hdir neither stages nor unstages `item`.
pub fn refusal(item: &Item) -> Option<String> {
    if item.change.is_submodule() {
        // its own settings would run programs nobody was asked about
        return Some(
            t(
                "하위 저장소는 여기서 stage하지 않습니다: 그 안의 설정이 프로그램을 실행할 수 있습니다. 터미널에서 git add 하세요",
                "A submodule is not staged here: its own settings can run programs. Use git add in a terminal",
            )
            .into(),
        );
    }
    (item.section == Section::Conflict).then(|| {
        t(
            "충돌한 파일은 여기서 stage하지 않습니다: 고친 뒤 터미널에서 git add 하세요",
            "A file in conflict is not staged here: resolve it, then use git add in a terminal",
        )
        .into()
    })
}

/// The files that staging the folder `path` would add.
fn folder(
    reader: &Reader,
    repo: &Repo,
    path: &OsStr,
    stop: Stop,
) -> Result<Result<Folder, End>, Trouble> {
    let done = reader.ok(&reader.untracked_args(repo, path), WIDE, stop)?;
    if done.truncated {
        return Ok(Err(End::Refused(crate::tr!(
            "{}에 파일이 너무 많습니다. 터미널에서 git add 하세요",
            "Too many files in {}. Use git add in a terminal",
            name(path)
        ))));
    }
    let files = done.out.split(|b| *b == 0).filter(|f| !f.is_empty());
    let files: Vec<OsString> = files.map(|f| os_from_bytes(f.to_vec())).collect();
    if let Some(inner) = files.iter().find(|f| os_bytes(f).ends_with(b"/")) {
        return Ok(Err(End::Refused(crate::tr!(
            "{}은(는) 다른 git 저장소입니다. 여기서 stage하지 않습니다",
            "{} is a git repository of its own, and is not staged here",
            name(inner)
        ))));
    }
    if files.is_empty() {
        return Ok(Err(End::Moved(vec![name(path)])));
    }
    Ok(Ok(Folder {
        path: path.to_os_string(),
        files,
    }))
}

/// A running [`Order`]. Nobody has to wait for it: it goes on when this is
/// dropped.
pub struct Job {
    pub order: Order,
    pub top: PathBuf,
    pub progress: Arc<Progress>,
    pub since: Instant,
    rx: mpsc::Receiver<End>,
}

impl Job {
    pub fn start(
        order: Order,
        top: PathBuf,
        now: Instant,
        work: impl FnOnce(&Order, &Progress) -> End + Send + 'static,
    ) -> Job {
        let (tx, rx) = mpsc::channel();
        let progress = Arc::new(Progress::default());
        let (its, shared) = (order.clone(), Arc::clone(&progress));
        // a thread that cannot start leaves `rx` disconnected
        let _ = std::thread::Builder::new()
            .name("hdir-git-write".into())
            .spawn(move || {
                let _ = tx.send(work(&its, &shared));
            });
        Job {
            order,
            top,
            progress,
            since: now,
            rx,
        }
    }

    pub fn stop(&self) {
        self.progress.stop.store(true, Ordering::SeqCst);
    }

    /// Do not wait for it to tidy up any longer.
    pub fn kill(&self) {
        self.stop();
        self.progress.kill.store(true, Ordering::SeqCst);
        self.progress.finder.cut();
    }

    pub fn stopping(&self) -> bool {
        self.progress.stop.load(Ordering::SeqCst)
    }

    /// How it ended, once.
    pub fn poll(&self) -> Option<End> {
        self.wait(Duration::ZERO)
    }

    pub fn wait(&self, most: Duration) -> Option<End> {
        match self.rx.recv_timeout(most) {
            Ok(end) => Some(end),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(End::Failed {
                why: t("작업이 중단됨", "it was interrupted").into(),
                said: Vec::new(),
                record: t("작업이 중단됨", "it was interrupted").into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::gitstat::testgit::git;

    fn ask(dir: &Path, args: &[&str]) -> Vec<u8> {
        let mut cmd = std::process::Command::new("git");
        cmd.envs(gitstat::testgit::alone()).arg("-C").arg(dir);
        // (a status that writes the index would run the hook)
        cmd.env("GIT_OPTIONAL_LOCKS", "0");
        let out = cmd.args(args).output().unwrap();
        assert!(out.status.success(), "{args:?} {out:?}");
        out.stdout
    }

    /// `git status --short`, sorted.
    fn short(dir: &Path) -> Vec<String> {
        let out = ask(dir, &["-c", "core.quotePath=false", "status", "--short"]);
        let mut all: Vec<String> = String::from_utf8_lossy(&out)
            .lines()
            .map(String::from)
            .collect();
        all.sort();
        all
    }

    fn status(dir: &Path) -> Status {
        let r = reader();
        let repo = r.open(dir, &|_| true, &|| false).unwrap();
        r.status(&repo, &|| false).unwrap().0
    }

    /// The order for the files `names` of `section`, as a list read now.
    fn order(dir: &Path, verb: Verb, section: Section, names: &[&str]) -> Order {
        let items: Vec<_> = status(dir)
            .items
            .into_iter()
            .filter(|i| i.section == section)
            .filter(|i| names.iter().any(|n| i.change.path == *n))
            .map(|i| (i.clone(), Stamp::of(dir, &i.change.path)))
            .collect();
        assert_eq!(items.len(), names.len(), "{names:?}");
        Order {
            items,
            ..Order::of(verb)
        }
    }

    fn carry(dir: &Path, order: &Order, yes: &HashSet<Seal>, progress: &Progress) -> End {
        let r = reader();
        Writer::alone(Duration::from_secs(20)).carry_out(
            &r,
            &|stop| r.open(dir, &|_| true, stop),
            order,
            &|seal| yes.contains(seal),
            progress,
        )
    }

    fn run(dir: &Path, order: &Order) -> End {
        carry(dir, order, &HashSet::new(), &Progress::default())
    }

    fn stage(dir: &Path, section: Section, names: &[&str]) -> End {
        run(dir, &order(dir, Verb::Stage, section, names))
    }

    fn unstage(dir: &Path, names: &[&str]) -> End {
        run(dir, &order(dir, Verb::Unstage, Section::Staged, names))
    }

    #[test]
    fn files_go_in_and_out_also_before_the_first_commit() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a", "1\n");
        write(d, "b", "1\n");
        assert_eq!(stage(d, Section::Untracked, &["a"]), End::Done(1));
        assert_eq!(short(d), ["?? b", "A  a"]);
        assert_eq!(unstage(d, &["a"]), End::Done(1));
        assert_eq!(short(d), ["?? a", "?? b"]);
        commit_all(d, "one");
        write(d, "a", "22\n");
        std::fs::remove_file(d.join("b")).unwrap();
        assert_eq!(stage(d, Section::Changed, &["a", "b"]), End::Done(2));
        assert_eq!(short(d), ["D  b", "M  a"]);
        assert_eq!(unstage(d, &["b"]), End::Done(1));
        assert_eq!(short(d), [" D b", "M  a"]);
    }

    #[test]
    fn a_name_is_only_itself() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        let mut odd = vec!["-n", "[ab]", "한글 이름 'q'", ":(top)z", "!x"];
        if cfg!(windows) {
            odd.retain(|n| !n.contains(':'));
        } else {
            odd.extend(["a*", "new\nline", "\"dq\""]);
        }
        for name in odd.iter().chain(&["ab", "a", "z", "x"]) {
            write(d, name, "1\n");
        }
        assert_eq!(stage(d, Section::Untracked, &odd), End::Done(odd.len()));
        let out = ask(d, &["ls-files", "-z"]);
        let staged: HashSet<_> = out.split(|b| *b == 0).filter(|b| !b.is_empty()).collect();
        assert_eq!(staged, odd.iter().map(|n| n.as_bytes()).collect());
        assert_eq!(unstage(d, &odd), End::Done(odd.len()));
        assert!(ask(d, &["ls-files", "-z"]).is_empty());
    }

    /// Nothing runs before the yes, the yes for looking is not enough, and
    /// what is stored went through the filter.
    #[test]
    fn hooks_and_filters_run_after_the_yes_and_not_before() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a", "1\n");
        write(d, ".gitattributes", "a filter=up\n");
        commit_all(d, "one");
        git(d, &["config", "filter.up.clean", "tr a-z A-Z"]);
        write(
            d,
            ".git/hooks/post-index-change",
            "#!/bin/sh\necho x > hooked\n",
        );
        #[cfg(unix)]
        crate::testutil::make_script(&d.join(".git/hooks/post-index-change"));
        write(d, "a", "word\n");
        let index = std::fs::read(d.join(".git/index")).unwrap();
        let first = order(d, Verb::Stage, Section::Changed, &["a"]);
        let End::AskRun(consent) = run(d, &first) else {
            panic!("it is to ask");
        };
        assert_eq!(consent.hooks, ["post-index-change"]);
        assert_eq!(consent.settings.len(), 1);
        assert!(!d.join("hooked").exists());
        assert_eq!(std::fs::read(d.join(".git/index")).unwrap(), index);
        let yes = HashSet::from([consent.seal]);
        let end = carry(d, &first, &yes, &Progress::default());
        assert_eq!(end, End::Done(1));
        assert_eq!(ask(d, &["cat-file", "blob", ":a"]), b"WORD\n");
        assert!(d.join("hooked").exists());
        // another content of the hook, or another filter: asked again
        write(d, "a", "other words\n");
        let next = order(d, Verb::Stage, Section::Changed, &["a"]);
        git(d, &["config", "filter.up.clean", "tr a-y A-Y"]);
        assert!(matches!(
            carry(d, &next, &yes, &Progress::default()),
            End::AskRun(_)
        ));
    }

    #[test]
    fn what_changed_since_the_list_is_not_staged() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a", "1\n");
        write(d, "b", "1\n");
        commit_all(d, "one");
        write(d, "a", "22\n");
        write(d, "b", "22\n");
        let seen = order(d, Verb::Stage, Section::Changed, &["a", "b"]);
        write(d, "b", "333\n");
        assert_eq!(run(d, &seen), End::Moved(vec!["b".into()]));
        assert_eq!(short(d), [" M a", " M b"]);
        // another terminal staged something else in between
        assert_eq!(stage(d, Section::Changed, &["a"]), End::Done(1));
        let seen = order(d, Verb::Unstage, Section::Staged, &["a"]);
        write(d, "a", "4444\n");
        git(d, &["add", "a"]);
        assert_eq!(run(d, &seen), End::Moved(vec!["a".into()]));
        assert_eq!(ask(d, &["cat-file", "blob", ":a"]), b"4444\n");
    }

    #[test]
    fn a_lock_is_told_and_left_alone() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a", "1\n");
        write(d, ".git/index.lock", "another's");
        let End::Locked(lock, Some(age)) = stage(d, Section::Untracked, &["a"]) else {
            panic!("it is locked");
        };
        assert!(lock.ends_with("index.lock") && age < Duration::from_secs(600));
        assert_eq!(std::fs::read(&lock).unwrap(), b"another's");
        // git is not even started: this one would find none
        let (r, o) = (reader(), order(d, Verb::Stage, Section::Untracked, &["a"]));
        let end = Writer::none().carry_out(
            &r,
            &|stop| r.open(d, &|_| true, stop),
            &o,
            &|_| true,
            &Progress::default(),
        );
        assert!(matches!(end, End::Locked(..)), "{end:?}");
        assert_eq!(short(d), ["?? a"]);
    }

    #[test]
    fn a_folder_is_staged_as_it_was_told() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, ".gitignore", "*.log\n");
        commit_all(d, "one");
        write(d, "new/a", "1\n");
        write(d, "new/deep/b", "1\n");
        write(d, "new/x.log", "1\n");
        let mut o = order(d, Verb::Stage, Section::Untracked, &["new"]);
        let End::AskFolders(told) = run(d, &o) else {
            panic!("it is to ask");
        };
        assert_eq!(told[0].files, ["new/a", "new/deep/b"]);
        assert_eq!(short(d), ["?? new/"]);
        o.folders = told;
        // one more since then
        write(d, "new/.env", "secret\n");
        assert!(matches!(run(d, &o), End::AskFolders(f) if f[0].files.len() == 3));
        std::fs::remove_file(d.join("new/.env")).unwrap();
        assert_eq!(run(d, &o), End::Done(2));
        assert_eq!(short(d), ["A  new/a", "A  new/deep/b"]);
    }

    #[test]
    fn a_repository_in_the_repository_is_not_staged() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a", "1\n");
        commit_all(d, "one");
        for (at, commit) in [("in/side", true), ("bare", false)] {
            write(d, &format!("{at}/f"), "1\n");
            git(&d.join(at), &["init", "-q", "-b", "main"]);
            if commit {
                commit_all(&d.join(at), "one");
            }
            let top = at.split('/').next().unwrap();
            let end = stage(d, Section::Untracked, &[top]);
            assert!(matches!(end, End::Refused(_)), "{at}: {end:?}");
        }
        // one that is tracked already
        git(d, &["add", "in/side"]);
        git(d, &["commit", "-q", "-m", "sub"]);
        write(d, "in/side/f", "2\n");
        commit_all(&d.join("in/side"), "two");
        let end = stage(d, Section::Changed, &["in/side"]);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert_eq!(
            short(d),
            ["?? bare/", " M in/side"]
                .map(String::from)
                .into_iter()
                .rev()
                .collect::<Vec<_>>()
        );
    }

    /// `reset` reads every file whose time changed, so also one that is not
    /// downloaded; `add` the ones it is given.
    #[test]
    fn files_that_are_not_downloaded_are_asked_about() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "away", "1\n");
        write(d, "b", "1\n");
        commit_all(d, "one");
        write(d, "b", "22\n");
        write(d, "new/away", "1\n");
        write(d, "new/c", "1\n");
        let r = crate::git_run::testrepo::reader_away("away");
        let go = |order: &Order| {
            Writer::alone(Duration::ZERO).carry_out(
                &r,
                &|stop| r.open(d, &|_| true, stop),
                order,
                &|_| true,
                &Progress::default(),
            )
        };
        let mut o = order(d, Verb::Stage, Section::Untracked, &["new"]);
        let End::AskFolders(told) = go(&o) else {
            panic!("it is to ask");
        };
        o.folders = told;
        assert_eq!(go(&o), End::AskDownload(1));
        assert_eq!(short(d), [" M b", "?? new/"]);
        o.downloads = 1;
        assert_eq!(go(&o), End::Done(2));
        // the one that is there needs no word
        let mut o = order(d, Verb::Stage, Section::Changed, &["b"]);
        assert_eq!(go(&o), End::Done(1));
        o = order(d, Verb::Unstage, Section::Staged, &["b"]);
        assert_eq!(go(&o), End::AskDownload(2));
        o.downloads = 2;
        assert_eq!(go(&o), End::Done(1));
    }

    /// The name of the file that is gone is the name of the folder too.
    #[test]
    fn a_file_that_became_a_folder_does_not_take_it_along() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "1\n");
        commit_all(d, "one");
        std::fs::remove_file(d.join("f")).unwrap();
        write(d, "f/secret", "another\n");
        let end = stage(d, Section::Changed, &["f"]);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        git(d, &["add", "-A"]);
        let end = unstage(d, &["f"]);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert_eq!(short(d), ["A  f/secret", "D  f"]);
    }

    #[test]
    fn a_folder_that_became_a_file_does_not_take_its_files_out() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a/b", "1\n");
        write(d, "a/c", "2\n");
        commit_all(d, "one");
        std::fs::remove_dir_all(d.join("a")).unwrap();
        write(d, "a", "3\n");
        let end = stage(d, Section::Untracked, &["a"]);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert_eq!(short(d), [" D a/b", " D a/c", "?? a"]);
    }

    #[test]
    fn a_file_in_a_folder_that_became_a_file_is_not_unstaged_with_it() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a/b", "1\n");
        write(d, "a/c", "2\n");
        commit_all(d, "one");
        std::fs::remove_dir_all(d.join("a")).unwrap();
        write(d, "a", "3\n");
        git(d, &["add", "-A"]);
        for one in ["a/b", "a"] {
            let end = unstage(d, &[one]);
            assert!(matches!(end, End::Refused(_)), "{one}: {end:?}");
            assert_eq!(short(d), ["A  a", "D  a/b", "D  a/c"]);
        }
        // a new file in place of the folder's name only leaves
        git(d, &["commit", "-q", "-m", "two"]);
        std::fs::remove_file(d.join("a")).unwrap();
        write(d, "a/new", "4\n");
        write(d, "a/two", "5\n");
        git(d, &["add", "-A"]);
        assert_eq!(unstage(d, &["a/new"]), End::Done(1));
        assert_eq!(short(d), ["?? a/new", "A  a/two", "D  a"]);
        git(d, &["reset", "-q", "--hard", "HEAD~1"]);
        let _ = std::fs::remove_dir_all(d.join("a"));
        write(d, "a", "3\n");
        git(d, &["add", "-A"]);
        // all of them together do nothing that was not asked for
        assert_eq!(unstage(d, &["a", "a/b", "a/c"]), End::Done(3));
        assert_eq!(short(d), [" D a/b", " D a/c", "?? a"]);
    }

    /// git's status says the same of both.
    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_elsewhere_now_is_not_staged() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        let point = |to: &str| {
            let _ = std::fs::remove_file(d.join("l"));
            std::os::unix::fs::symlink(to, d.join("l")).unwrap();
        };
        point("first");
        commit_all(d, "one");
        point("other");
        let seen = order(d, Verb::Stage, Section::Changed, &["l"]);
        let of = || Stamp::of(d, OsStr::new("l")).unwrap();
        let was = of();
        point("wrong");
        assert_eq!(run(d, &seen), End::Moved(vec!["l".into()]));
        // also where the clock of the disk is too coarse to tell, and the
        // other name is as long
        let modified = was.modified;
        assert_ne!(Stamp { modified, ..of() }, was);
        point("other");
        assert_eq!(stage(d, Section::Changed, &["l"]), End::Done(1));
    }

    #[test]
    fn a_conflict_stays_one() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "a", "1\n");
        commit_all(d, "one");
        git(d, &["switch", "-q", "-c", "other"]);
        write(d, "a", "2\n");
        commit_all(d, "two");
        git(d, &["switch", "-q", "main"]);
        write(d, "a", "3\n");
        commit_all(d, "three");
        let mut merge = std::process::Command::new("git");
        merge.envs(gitstat::testgit::alone()).arg("-C").arg(d);
        merge.args(["-c", "user.name=t", "-c", "user.email=t@t"]);
        let merged = merge.args(["merge", "-q", "other"]).output().unwrap();
        assert!(!merged.status.success());
        let end = stage(d, Section::Conflict, &["a"]);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert_eq!(short(d), ["UU a"]);
    }

    #[test]
    fn a_filter_that_fails_says_why_and_nothing_is_staged() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, ".gitattributes", "a filter=no\n");
        commit_all(d, "one");
        git(d, &["config", "filter.no.clean", "echo because >&2; false"]);
        git(d, &["config", "filter.no.required", "true"]);
        write(d, "a", "1\n");
        let o = order(d, Verb::Stage, Section::Untracked, &["a"]);
        let End::AskRun(consent) = run(d, &o) else {
            panic!("it is to ask");
        };
        let progress = Progress::default();
        let end = carry(d, &o, &HashSet::from([consent.seal]), &progress);
        let End::Failed { why, said, record } = end else {
            panic!("{end:?}");
        };
        assert!(!record.contains("because"), "{record}");
        assert!(
            !why.is_empty() && said.iter().any(|l| l == "because"),
            "{said:?}"
        );
        assert!(!progress.line().is_empty());
        assert_eq!(short(d), ["?? a"]);
    }

    /// git and the shell name the command that failed as it is written, and
    /// what is said here is also written to the record of failures.
    #[test]
    fn a_failure_does_not_tell_the_values_that_were_hidden() {
        let long = format!("TOKEN=s3cret-word ./no-such-tool {}", "x".repeat(6000));
        for (command, named) in [
            ("TOKEN=s3cret-word ./no-such-tool", true),
            (
                "TOKEN=s3cret-word ./no-such-tool --in %f --key=s3cret-too",
                true,
            ),
            // without a space in them
            ("TOKEN=s3cret-word;./no-such-tool", false),
            ("https://me:s3cret-word@example.invalid/x", false),
            ("./no-such-tool;s3cret-word=%f", false),
            // an ordinary word, or a short one, behind the name of the file
            ("./no-such-tool %f correct-horse", false),
            ("./no-such-tool %f z9q", false),
            // the shell names one line of it
            (
                "export TOKEN=s3cret-word\n./no-such-tool --k=s3cret-two (",
                false,
            ),
            // git names its start only
            (long.as_str(), false),
        ] {
            let Some(tmp) = repo() else { return };
            let d = tmp.path();
            write(d, ".gitattributes", "a filter=no\n");
            commit_all(d, "one");
            git(d, &["config", "filter.no.clean", command]);
            git(d, &["config", "filter.no.required", "true"]);
            write(d, "a", "1\n");
            let o = order(d, Verb::Stage, Section::Untracked, &["a"]);
            let r = reader();
            let end = Writer::alone(Duration::ZERO).carry_out(
                &r,
                &|stop| r.open(d, &|_| true, stop),
                &o,
                &|_| true,
                &Progress::default(),
            );
            let End::Failed { why, said, record } = end else {
                panic!("{end:?}");
            };
            let all = format!("{why}\n{record}\n{}", said.join("\n"));
            assert!(!all.contains("s3cret"), "{all}");
            assert!(
                !all.contains("correct-horse") && !all.contains("z9q"),
                "{all}"
            );
            if command.len() > 4000 {
                assert!(all.contains("너무 긺"), "{all}");
            }
            if command.contains('\n') || command.len() > 4000 {
                continue;
            }
            let marks = ["숨김", "./no-such-tool (이 저장소 안)"];
            assert!(marks.iter().any(|m| all.contains(m)), "{all}");
            // where the program can be told, it is
            let told = "'./no-such-tool (이 저장소 안) (앞의 변수는 숨김)'";
            assert_eq!(all.contains(told), named, "{all}");
        }
    }

    /// It is the user's own, which nobody asks about, and gone when git ends.
    #[test]
    fn a_filter_that_takes_itself_out_of_the_settings_is_not_taken_for_git() {
        let Some(tmp) = repo() else { return };
        let d = &tmp.path().join("r");
        std::fs::create_dir(d).unwrap();
        git(d, &["init", "-q", "-b", "main"]);
        write(d, "b", "1\n");
        commit_all(d, "one");
        let config = tmp.path().join("own");
        let text = "[filter \"no\"]\n\tclean = sh ../f.sh\n\trequired = true\n";
        std::fs::write(&config, text).unwrap();
        let script = "rm \"$GIT_CONFIG_GLOBAL\"\necho 'error: TOKEN=abc' >&2\nexit 1\n";
        write(tmp.path(), "f.sh", script);
        write(d, ".git/info/attributes", "a filter=no\n");
        write(d, "a", "1\n");
        let o = order(d, Verb::Stage, Section::Untracked, &["a"]);
        let r = crate::git_run::testrepo::reader_with(&config);
        let mut writer = Writer::alone(Duration::from_secs(20));
        writer
            .envs
            .push(("GIT_CONFIG_GLOBAL".into(), config.clone().into()));
        let end = writer.carry_out(
            &r,
            &|stop| r.open(d, &|_| true, stop),
            &o,
            &|_| panic!("nothing of the repository runs"),
            &Progress::default(),
        );
        let End::Failed { why, record, .. } = end else {
            panic!("{end:?}");
        };
        assert!(!config.exists() && why.contains("TOKEN"), "{why}");
        assert!(!record.contains("TOKEN"), "{record}");
    }

    /// git is asked first, and tidies up: the next one works.
    #[test]
    fn stopped_in_a_slow_filter_the_index_is_whole() {
        for (filter, grace) in [
            ("echo > ../began; sleep 60; cat", 20_000),
            // one that never stops writing
            ("echo > ../began; yes >&2", 20_000),
            // one that does not listen, also when git has ended
            (
                "trap '' TERM; echo > ../began; for i in $(seq 600); do echo >> ../alive; sleep 0.1; done",
                300,
            ),
        ] {
            let Some(tmp) = repo() else { return };
            let d = &tmp.path().join("r");
            std::fs::create_dir(d).unwrap();
            git(d, &["init", "-q", "-b", "main"]);
            write(d, "a", "1\n");
            write(d, ".gitattributes", "slow filter=slow\n");
            commit_all(d, "one");
            git(d, &["config", "filter.slow.clean", filter]);
            write(d, "slow", "1\n");
            let o = order(d, Verb::Stage, Section::Untracked, &["slow"]);
            let index = std::fs::read(d.join(".git/index")).unwrap();
            let progress = Progress::default();
            let started = Instant::now();
            let end = std::thread::scope(|s| {
                let work = s.spawn(|| {
                    let r = reader();
                    Writer::alone(Duration::from_millis(grace)).carry_out(
                        &r,
                        &|stop| r.open(d, &|_| true, stop),
                        &o,
                        &|_| true,
                        &progress,
                    )
                });
                while !tmp.path().join("began").exists() {
                    assert!(started.elapsed() < Duration::from_secs(60) && !work.is_finished());
                    std::thread::sleep(Duration::from_millis(5));
                }
                progress.stop.store(true, Ordering::SeqCst);
                work.join().unwrap()
            });
            assert!(started.elapsed() < Duration::from_secs(50), "{filter}");
            let alive = || std::fs::read(tmp.path().join("alive")).ok();
            let then = alive();
            std::thread::sleep(Duration::from_millis(700));
            assert_eq!(alive(), then, "it still runs");
            let End::Stopped { lock } = end else {
                panic!("{filter}: {end:?}");
            };
            assert_eq!(std::fs::read(d.join(".git/index")).unwrap(), index);
            // (killed, git leaves it; then it is told)
            let there = d.join(".git/index.lock").exists();
            assert_eq!(lock.is_some(), there, "{filter}");
            if cfg!(unix) && grace > 1000 {
                assert!(!there);
            }
            // (as the user would, told of it)
            if there {
                std::fs::remove_file(d.join(".git/index.lock")).unwrap();
            }
            if grace > 1000 {
                assert_eq!(stage_any(d, "a2"), End::Done(1));
            }
        }
    }

    fn stage_any(d: &Path, name: &str) -> End {
        write(d, name, "1\n");
        let o = order(d, Verb::Stage, Section::Untracked, &[name]);
        let r = reader();
        Writer::alone(Duration::ZERO).carry_out(
            &r,
            &|stop| r.open(d, &|_| true, stop),
            &o,
            &|_| true,
            &Progress::default(),
        )
    }

    /// Whatever is in a word, it comes to the program as one, and to the file
    /// what the program says; a word that would not is refused.
    #[test]
    fn odd_words_go_through_the_way_to_a_file() {
        let words = [
            "a b",
            "%PATH%",
            "%HDIR_Q%",
            "%",
            "^c^",
            "a&b",
            "&",
            "c's",
            "!x!",
            "(x)|<y>",
            "a\\b",
            "*",
            "$HOME",
            "`x`",
            "한글 이름",
            "-n",
            ">z",
        ];
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("in %OS% & ^here");
        let mut argv: Vec<OsString> = ["git", "rev-parse", "--sq-quote"].map(Into::into).into();
        argv.extend(words.map(OsString::from));
        let mut set = gitstat::testgit::alone();
        let given = into_file(argv, &file, &mut set).unwrap();
        let mut cmd = std::process::Command::new(&given[0]);
        let out = cmd.args(&given[1..]).envs(set).current_dir(dir.path());
        let out = out.output().unwrap();
        assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
        let quoted = |word: &str| {
            let word = word.replace('\'', "'\\''").replace('!', "'\\!'");
            format!(" '{word}'")
        };
        let expected: String = words.iter().map(|w| quoted(w)).collect();
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim_end(), expected);
        assert_eq!(dir.path().read_dir().unwrap().count(), 1, "one file");

        for word in ["a\"b", "a\\", "a\nb", "a\rb", ""] {
            let given = into_file(vec!["git".into(), word.into()], &file, &mut Vec::new());
            assert_eq!(given.is_none(), cfg!(windows), "{word:?}");
        }
    }

    /// Git reads the list of the paths while its folder is held, in a temp
    /// folder that is open to all.
    #[cfg(windows)]
    #[test]
    fn git_stages_by_a_list_that_nobody_else_can_change() {
        use crate::temp_copy::tests::{assert_closed, open_temp};
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        let (_t, temp) = open_temp();
        let names = ["한글 이름 'q'", "b"];
        for name in names.iter().chain(&["other"]) {
            write(d, name, "1\n");
        }
        let list = pathspecs(&names.map(OsString::from), &temp).unwrap();
        assert_closed(&list);
        let writer = Writer::alone(Duration::from_secs(20)).with_temp(&temp);
        let args = write_args(d, Verb::Stage, &list);
        let ran = writer.run(&args, &Progress::default()).unwrap();
        assert_eq!(ran.code, Some(0), "{}", ran.text());
        drop(list);
        assert_eq!(short(d), ["?? other", "A  \"한글 이름 'q'\"", "A  b"]);
        // all the way
        let r = reader();
        let end = writer.carry_out(
            &r,
            &|stop| r.open(d, &|_| true, stop),
            &order(d, Verb::Stage, Section::Untracked, &["other"]),
            &|_| true,
            &Progress::default(),
        );
        assert_eq!(end, End::Done(1));
        assert_eq!(temp.read_dir().unwrap().count(), 1, "the probe");
    }

    /// What git says on a terminal of its own comes by way of a file: git
    /// writes to it while its folder is held.
    #[test]
    fn what_git_says_on_another_terminal_comes_by_a_file_of_ones_own() {
        let Some(tmp) = repo() else { return };
        #[cfg(windows)]
        let (_t, temp) = crate::temp_copy::tests::open_temp();
        #[cfg(not(windows))]
        let (_t, temp) = {
            let t = tempfile::tempdir().unwrap();
            let temp = t.path().to_path_buf();
            (t, temp)
        };
        let before = temp.read_dir().unwrap().count();
        let writer = Writer::alone(Duration::from_secs(20)).with_temp(&temp);
        let at = temp.clone();
        let terminal = move |argv: Vec<OsString>, set: &[(OsString, OsString)], _: &[&str]| {
            let folder = at.read_dir().unwrap().flatten().map(|e| e.path());
            let folder = folder.filter(|p| p.is_dir()).last().unwrap();
            let file = folder.join("text");
            assert_eq!(std::fs::read(&file).unwrap(), b"");
            let mut cmd = std::process::Command::new(&argv[0]);
            cmd.args(&argv[1..]).envs(set.iter().cloned());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                crate::temp_copy::tests::assert_closed(&file);
                // (CREATE_NO_WINDOW: a console other than that of the tests)
                cmd.creation_flags(0x0800_0000);
            }
            let out = cmd.output().unwrap();
            assert!(out.stdout.is_empty(), "{out:?}");
            Ok::<_, String>(out.status.code())
        };
        let progress = Progress {
            terminal: Some(Arc::new(terminal)),
            ..Progress::default()
        };
        let mut args: Vec<OsString> = vec!["-C".into(), tmp.path().into()];
        args.extend(["rev-parse", "--sq-quote", "한글", "b"].map(OsString::from));
        let ran = writer.in_terminal(&args, &progress, true).unwrap();
        assert_eq!((ran.code, ran.text().trim()), (Some(0), "'한글' 'b'"));
        assert_eq!(temp.read_dir().unwrap().count(), before);
    }

    #[test]
    fn what_is_said_is_kept_from_its_end() {
        let mut all = Vec::new();
        for i in 0..20_000 {
            keep(&mut all, format!("line {i}\r\n").as_bytes());
        }
        assert!(all.len() <= SAID);
        assert_eq!(said(&all).last().unwrap(), "line 19999");
        assert_eq!(said(&all).len(), 100);
        assert!(!said_last(b"one\n\x1b[31mtwo\n\n").unwrap().contains('\x1b'));
        assert_eq!(said_last(b"\n\n"), None);
    }
}
