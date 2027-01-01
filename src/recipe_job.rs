//! A recipe under way (HDIR-571, docs/recipes.md §4): one worker at a time
//! does what [`Run`] says is next. What only the app can do (a copy through
//! its jobs, a password on the terminal, the window of a log) it is told by
//! [`Job::tick`], and it says how that went.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

use crate::i18n::t;
use crate::recipe_exec::{Hands, Output, Went, perform};
use crate::recipe_plan::{Found, look, same};
use crate::recipe_run::{Came, Do, End, Next, Run, State, the_one};

/// Files of one folder that go to one folder of the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub dir: PathBuf,
    pub names: Vec<OsString>,
    /// The folder on the server.
    pub to: OsString,
}

/// What a `sync` is about to delete on the server, not all of which the
/// person was told of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deletes {
    /// The folder on the server.
    pub to: String,
    pub all: usize,
    /// The names of what was not shown before.
    pub unseen: Vec<String>,
}

/// What the app is to do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
    /// Send these, then [`Job::copied`].
    Copy(Batch),
    /// Run this on the terminal, then [`Job::ran`].
    Terminal(Vec<OsString>),
    /// Open the window that follows this log, then [`Job::ran`]: 0, or why it
    /// did not open.
    Follow(Do),
    /// Ask the person this, then [`Job::answered`].
    Question(String),
    /// The same, before a `sync` deletes this.
    Deletes(Deletes),
    /// The step under way failed: [`Job::retry`], [`Job::skip`] or
    /// [`Job::give_up`].
    Asks,
    Over(End),
}

/// What became of a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    Done,
    /// Why it did not come to its end; what it did by then is not known.
    Partly(String),
    /// Why it did nothing.
    Nothing(String),
}

/// How a worker ended.
enum Did {
    Went(Went),
    Files(Result<Vec<Found>, String>),
}

/// What a step waits for.
enum Waits {
    Nothing,
    Worker(Receiver<Did>),
    /// The app, with what is still to be sent after this.
    Copy(VecDeque<Batch>, Option<OsString>),
    /// The app: the terminal, or the window of a log.
    Terminal,
    /// The person.
    Answer,
}

pub struct Job {
    pub name: String,
    pub server: String,
    run: Run,
    hands: Hands,
    /// What the step under way (or the one that failed) wrote.
    out: Output,
    cancel: Arc<AtomicBool>,
    what: Option<Do>,
    /// What the person is asked about now: whether it may be deleted.
    gone: Option<Vec<Vec<u8>>>,
    waits: Waits,
    /// The step under way, or the one that failed, may have changed something
    /// (also in an earlier try).
    touched: bool,
    /// Of the failed steps that were passed over, why they failed.
    passed: Vec<(usize, Fate)>,
    /// What a `sync` left on the server, by step (see [`Went::Left`]).
    left: Vec<(usize, Vec<String>)>,
    /// What the app was told last of what it is to decide.
    told: Option<Want>,
}

impl Job {
    pub fn new(name: String, server: String, run: Run, hands: Hands) -> Job {
        Job {
            name,
            server,
            out: Output::without(run.secrets().clone()),
            run,
            hands,
            cancel: Arc::default(),
            what: None,
            gone: None,
            waits: Waits::Nothing,
            touched: false,
            passed: Vec::new(),
            left: Vec::new(),
            told: None,
        }
    }

    /// What became of each step. `ended`: why the one under way does not come
    /// to its end.
    pub fn fates(&self, ended: &str) -> Vec<Fate> {
        // (a password is asked for before anything is done)
        let works = matches!(self.waits, Waits::Worker(_)) && self.acts();
        let of = |(i, state): (usize, &State)| match state {
            State::Done => Fate::Done,
            State::Failed(why) => self.fate(self.touched, why.clone()),
            State::Running => self.fate(self.touched || works, ended.into()),
            State::Waiting if i == self.run.at() && self.touched => {
                // (to be done again, and then the run was stopped)
                let stopped = t("여기서 멈춤", "stopped here");
                let why = if self.run.is_over() { stopped } else { ended };
                Fate::Partly(why.into())
            }
            State::Waiting => Fate::Nothing(t("시작하지 않음", "not started").into()),
            State::Skipped => {
                let why = self.passed.iter().find(|(at, _)| *at == i);
                why.map_or(Fate::Nothing(String::new()), |(_, fate)| fate.clone())
            }
        };
        self.run.states().iter().enumerate().map(of).collect()
    }

    fn fate(&self, touched: bool, why: String) -> Fate {
        match touched {
            true => Fate::Partly(why),
            false => Fate::Nothing(why),
        }
    }

    /// What step `at` found on the server to delete, and left there.
    pub fn left(&self, at: usize) -> &[String] {
        let of = self.left.iter().find(|(step, _)| *step == at);
        of.map_or(&[], |(_, names)| names)
    }

    /// The step is a command, a folder to sync, a service or a container: once
    /// it began, it may have changed something. (Of a copy the app hands back what was sent.)
    fn acts(&self) -> bool {
        matches!(
            self.what,
            Some(Do::Sync { .. } | Do::Run { .. } | Do::Service { .. } | Do::Docker { .. })
        )
    }

    /// A new connection, say.
    pub fn set_hands(&mut self, hands: Hands) {
        self.hands = hands;
    }

    pub fn run(&self) -> &Run {
        &self.run
    }

    pub fn output(&self) -> &Output {
        &self.out
    }

    /// Go on, if something came. Never blocks. What the app is to decide it
    /// is told once.
    pub fn tick(&mut self) -> Option<Want> {
        match &mut self.waits {
            Waits::Copy(..) | Waits::Terminal | Waits::Answer => return None,
            Waits::Nothing => {}
            Waits::Worker(rx) => {
                let did = match rx.try_recv() {
                    Ok(did) => did,
                    Err(TryRecvError::Empty) => return None,
                    Err(TryRecvError::Disconnected) => {
                        let why = t("작업이 갑자기 끝남", "the worker ended unexpectedly");
                        Did::Went(Went::Failed(why.into()))
                    }
                };
                self.waits = Waits::Nothing;
                if let Some(want) = self.did(did) {
                    return Some(want);
                }
            }
        }
        let want = match self.run.advance() {
            Next::Do(_, what) => return self.start(what),
            Next::Busy => return None,
            Next::Asks => Want::Asks,
            Next::Over(end) => Want::Over(end),
        };
        let news = self.told.as_ref() != Some(&want);
        self.told = Some(want.clone());
        news.then_some(want)
    }

    fn start(&mut self, what: Do) -> Option<Want> {
        self.told = None;
        // (of all steps: a log may have what an earlier one was given)
        self.out = Output::without(self.run.secrets().clone());
        self.cancel = Arc::default();
        if matches!(what, Do::LogUnit { .. } | Do::LogPath(_)) {
            self.waits = Waits::Terminal;
            return Some(Want::Follow(what));
        }
        if let Do::Confirm(text) = what {
            self.waits = Waits::Answer;
            return Some(Want::Question(text));
        }
        let (hands, out) = (self.hands.clone(), self.out.clone());
        let cancel = Arc::clone(&self.cancel);
        let (tx, rx) = sync_channel(1);
        self.what = Some(what.clone());
        let work = move || {
            let moved = (!what.is_here()).then(|| hands.moved()).flatten();
            let did = match (&what, moved) {
                (_, Some(why)) => Did::Went(Went::NotRun(why)),
                (Do::Copy { .. }, _) => Did::Files(files(&what, &hands, &cancel)),
                _ => Did::Went(perform(&what, &hands, &cancel, &out)),
            };
            let _ = tx.send(did);
        };
        let thread = std::thread::Builder::new().name("hdir-recipe".into());
        match thread.spawn(work) {
            Ok(_) => self.waits = Waits::Worker(rx),
            Err(e) => self.came(Came::Failed(e.to_string())),
        }
        None
    }

    fn came(&mut self, how: Came) {
        self.waits = Waits::Nothing;
        self.touched &= matches!(how, Came::Failed(_));
        let how = match how {
            // (it goes into the journal and the record of failures)
            Came::Failed(why) => Came::Failed(self.out.blot(&why)),
            how => how,
        };
        self.run.came(self.run.at(), how);
    }

    fn did(&mut self, did: Did) -> Option<Want> {
        match did {
            Did::Went(Went::Done) => self.came(Came::Done { file: None }),
            Did::Went(Went::Left(names)) => {
                let text = |n: &Vec<u8>| self.out.blot(&String::from_utf8_lossy(n));
                let names = names.iter().map(text).collect();
                self.left.push((self.run.at(), names));
                self.came(Came::Done { file: None });
            }
            Did::Went(Went::Failed(why)) => {
                self.touched |= self.acts();
                self.came(Came::Failed(why));
            }
            Did::Went(Went::NotRun(why)) | Did::Files(Err(why)) => self.came(Came::Failed(why)),
            // (ended while the worker was at it: nobody waits for `sudo`)
            Did::Went(Went::Terminal(_)) if self.cancel.load(Ordering::Relaxed) => {
                self.came(Came::Failed(crate::session::cancelled_msg().into()));
            }
            Did::Went(Went::Terminal(argv)) => {
                self.waits = Waits::Terminal;
                return Some(Want::Terminal(argv));
            }
            // (ended while it counted)
            Did::Went(Went::Deletes(_)) if self.cancel.load(Ordering::Relaxed) => {
                self.came(Came::Failed(crate::session::cancelled_msg().into()));
            }
            Did::Went(Went::Deletes(counts)) => {
                let Some(Do::Sync { sync, known }) = &self.what else {
                    return None;
                };
                let known: HashSet<&Vec<u8>> = known.iter().collect();
                let unseen = counts.lost().filter(|g| !known.contains(g));
                let want = Want::Deletes(Deletes {
                    to: sync.to.to_string_lossy().into_owned(),
                    all: counts.lost().count(),
                    unseen: unseen
                        .map(|g| String::from_utf8_lossy(g).into_owned())
                        .collect(),
                });
                self.gone = Some(counts.lost().cloned().collect());
                self.waits = Waits::Answer;
                return Some(want);
            }
            Did::Went(Went::NotHere) => {
                let why = t("여기서 할 수 없는 단계", "a step that is not for a worker");
                self.came(Came::Failed(why.into()));
            }
            Did::Files(Ok(files)) => {
                let Some(Do::Copy { to, many, .. }) = &self.what else {
                    return None;
                };
                match batches(&files, to) {
                    Ok(batches) => return self.send(batches, the_one(&files, *many)),
                    Err(why) => self.came(Came::Failed(why)),
                }
            }
        }
        None
    }

    /// The next batch, or the copy is done.
    fn send(&mut self, mut rest: VecDeque<Batch>, file: Option<OsString>) -> Option<Want> {
        // (cancelled while the files were looked for, or between two folders)
        if self.cancel.load(Ordering::Relaxed) {
            self.came(Came::Failed(crate::session::cancelled_msg().into()));
            return None;
        }
        let Some(batch) = rest.pop_front() else {
            self.came(Came::Done { file });
            return None;
        };
        self.waits = Waits::Copy(rest, file);
        Some(Want::Copy(batch))
    }

    /// Something of the copy under way is on the server, however it ends.
    pub fn sent_some(&mut self) {
        self.touched |= matches!(self.waits, Waits::Copy(..));
    }

    /// How the copy that was asked for ended. What there is to do next comes
    /// from [`Job::tick`], or, with more folders to send, from here.
    pub fn copied(&mut self, how: Result<(), String>) -> Option<Want> {
        let (rest, file) = match std::mem::replace(&mut self.waits, Waits::Nothing) {
            Waits::Copy(rest, file) => (rest, file),
            other => {
                self.waits = other;
                return None;
            }
        };
        match how {
            Ok(()) => {
                self.touched = true;
                self.send(rest, file)
            }
            Err(why) => {
                self.came(Came::Failed(why));
                None
            }
        }
    }

    /// The exit code of what was run on the terminal, or why it was not run.
    /// A log: 0 when its window is open, or why not.
    pub fn ran(&mut self, how: Result<i32, String>) {
        if !matches!(self.waits, Waits::Terminal) {
            return;
        }
        let how = match how {
            Ok(0) => Came::Done { file: None },
            Ok(code) => {
                self.touched = true;
                Came::Failed(crate::tr!("종료 코드 {code}", "exit code {code}"))
            }
            Err(why) => Came::Failed(why),
        };
        self.came(how);
    }

    /// Whether the person has a question to answer before it goes on.
    pub fn is_asking(&self) -> bool {
        matches!(self.waits, Waits::Answer)
    }

    /// The answer to a [`Want::Question`] or [`Want::Deletes`]; `false`: the
    /// run ends before it.
    pub fn answered(&mut self, yes: bool) {
        if !self.is_asking() {
            return;
        }
        self.waits = Waits::Nothing;
        match (yes, self.gone.take()) {
            (false, _) => self.run.refuse(),
            (true, None) => self.came(Came::Done { file: None }),
            // (it counts once more: this may have taken long)
            (true, Some(gone)) => {
                self.run.agree(gone.clone());
                if let Some(Do::Sync { sync, .. }) = self.what.clone() {
                    self.start(Do::Sync { sync, known: gone });
                }
            }
        }
    }

    /// What waits for the terminal is looked at once more by the worker: it
    /// waited for long.
    pub fn look_again(&mut self) {
        if matches!(self.waits, Waits::Terminal)
            && let Some(what @ Do::Service { .. }) = self.what.clone()
        {
            self.start(what);
        }
    }

    pub fn retry(&mut self) {
        self.told = None;
        self.run.retry();
    }

    pub fn skip(&mut self) {
        self.told = None;
        let at = self.run.at();
        if let Some(State::Failed(why)) = self.run.states().get(at) {
            let why = crate::tr!("{why} (건너뜀)", "{why} (passed over)");
            self.passed.push((at, self.fate(self.touched, why)));
        }
        self.touched = false;
        self.run.skip();
    }

    pub fn give_up(&mut self) {
        self.run.give_up();
    }

    /// Stop when the step under way has ended.
    pub fn stop_after(&mut self) {
        self.run.stop_after();
    }

    /// End the step under way: it fails. A copy that runs, or the terminal, is
    /// the app's to end.
    pub fn cancel_step(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel_step();
    }
}

/// The files of a copy as they are now: those that were shown, if any were.
fn files(what: &Do, hands: &Hands, cancel: &AtomicBool) -> Result<Vec<Found>, String> {
    let Do::Copy {
        pattern,
        many,
        shown,
        ..
    } = what
    else {
        return Ok(Vec::new());
    };
    let looked = look(&hands.base, hands.of_folder, pattern, cancel)?;
    if let Some(shown) = shown {
        same(shown, &looked.files)?;
    }
    Ok(looked.chosen(*many)?.to_vec())
}

/// `files`, folder by folder.
fn batches(files: &[Found], to: &OsString) -> Result<VecDeque<Batch>, String> {
    let mut seen = HashSet::new();
    let mut out: VecDeque<Batch> = VecDeque::new();
    for f in files {
        let (Some(dir), Some(name)) = (f.path.parent(), f.path.file_name()) else {
            continue;
        };
        if !seen.insert(name) {
            let name = crate::compare_view::sanitize_upto(&name.to_string_lossy(), 100);
            return Err(crate::tr!(
                "같은 이름의 파일이 둘 이상이라 서버에서 서로 덮어씀: {name}",
                "several files of one name would replace each other on the server: {name}"
            ));
        }
        match out.iter_mut().find(|b| b.dir == dir) {
            Some(b) => b.names.push(name.into()),
            None => out.push_back(Batch {
                dir: dir.into(),
                names: vec![name.into()],
                to: to.clone(),
            }),
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "recipe_job_tests.rs"]
mod tests;
