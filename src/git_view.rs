//! The Git pane (HDIR-329): the changed files, history, branches and stashes
//! of the repository of a folder. git never runs on the UI thread: a worker
//! reads the lists, another one the two sides of a diff. What is to be staged
//! is told to the app, which has it done (`git_do`).

use crate::spots;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::compare_view::{CompareView, sanitize};
use crate::git::{self, Commit, Oid, Section, Side, Status};
use crate::git_discard;
use crate::git_do::{self, Order, Verb};
use crate::git_lists::{self, Data, Head, Key, Tone, What};
use crate::git_run::{Doing, Listed, Reader, Refused, Repo, Stop, Trouble};
use crate::git_stash::Act;
use crate::git_switch::{self, To};
use crate::git_trust::{self, Kind, Seal};
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::Cmd;
use crate::theme::Theme;
use crate::ui::{CARET, fit_width, tail_width};

/// What a key asks of the app.
pub enum Outcome {
    None,
    Close,
    Notice(String),
    /// Open this compare over everything.
    Diff(Box<CompareView>),
    /// Show this file in the panel.
    GoTo(PathBuf),
    Edit(PathBuf),
    /// Ask first: this link leads out of the repository's files, to there.
    EditAway(PathBuf, PathBuf),
    /// Ask whether to open the repository all the same.
    AskTrust(Refused),
    /// Do this to the repository.
    Write(Box<Order>),
    /// Ask for the address of a repository to get.
    AskClone,
    /// Ask for the name of a new branch, which starts at the one named here.
    AskBranch(String),
    /// Ask for the message of a new stash; `true`: there are files that are
    /// not tracked.
    AskStash(bool),
    /// Ask whether to drop this one.
    AskDrop(Box<git::Stash>),
    /// Ask whether to stop the git that is changing the repository.
    AskStop,
    /// Ask whether to fetch, pull or push.
    AskTalk,
}

/// A git that writes is asked for while another has not ended.
pub fn before_runs() -> &'static str {
    t(
        "앞의 git이 아직 끝나지 않음",
        "The git before has not ended",
    )
}

/// What a key of the lists came to. The changes it would take are only
/// named here: they are copied when the key is carried out.
enum Taken {
    Out(Outcome),
    Stage {
        verb: Verb,
        chosen: Vec<usize>,
        group: bool,
    },
    Discard(Vec<usize>),
}

fn notice(ko: &'static str, en: &'static str) -> Outcome {
    Outcome::Notice(t(ko, en).into())
}

/// Opens the repository of a folder, as far as the user allowed it. Done
/// anew for every read: the settings may have changed.
#[derive(Clone)]
struct Opener {
    reader: Arc<Reader>,
    /// The folder the pane was opened on, then the top of its repository.
    dir: PathBuf,
    /// `dir` is the top of the repository the pane is about: it was read.
    known: bool,
    /// The folder of `git-trust.toml`; `None`: a yes is for this pane only.
    trust: Option<PathBuf>,
    /// What the user said yes to in this pane.
    yes: Option<Seal>,
}

impl Opener {
    /// Blocking.
    fn open(&self, stop: &dyn Fn() -> bool) -> Result<Repo, Trouble> {
        let trusted = |seal: &Seal| {
            self.yes.as_ref() == Some(seal)
                || self
                    .trust
                    .as_deref()
                    .is_some_and(|folder| git_trust::load(folder, Kind::Look).contains(seal))
        };
        let got = self.reader.open(&self.dir, &trusted, stop);
        // another one around it is not shown, nor asked about, when the
        // pane's own is gone
        let top = match &got {
            Ok(repo) => &repo.top,
            Err(Trouble::Settings(refused)) => &refused.top,
            Err(_) => return got,
        };
        if self.known && *top != self.dir {
            return Err(Trouble::Gone(top.clone()));
        }
        got
    }
}

/// What a worker is to read.
struct Task {
    /// The user's yes, to write down first.
    yes: Option<(PathBuf, Seal)>,
    /// The status too: it tells the branch, and the commit checked out.
    status: bool,
    /// The list shown, when that is another one: its number, and what it is.
    page: Option<(u64, What, Want)>,
    head: Head,
}

/// How much of a list to read.
enum Want {
    /// All of it; of a history this many commits.
    Whole(usize),
    /// What comes after this many commits, from there back.
    After(Oid, usize),
}

enum Got {
    Whole(Data),
    After(Listed<Commit>),
}

struct Answer {
    /// `Err`: the repository did not open, and nothing was read. `None`:
    /// that is not known, the worker died.
    open: Option<Result<(Repo, Option<Doing>), Trouble>>,
    status: Option<Result<Data, Trouble>>,
    page: Option<(u64, Result<Got, Trouble>)>,
    /// Why the yes could not be written down.
    unsaved: Option<String>,
}

impl Answer {
    fn failed(why: Trouble, unsaved: Option<String>) -> Answer {
        Answer {
            open: Some(Err(why)),
            status: None,
            page: None,
            unsaved,
        }
    }
}

/// Do `task`. Blocking.
fn work(opener: &Opener, task: Task, stop: &AtomicBool) -> Answer {
    let unsaved = match (task.yes, &opener.trust) {
        (Some((own, seal)), Some(folder)) => {
            git_trust::remember(folder, Kind::Look, &own, &seal).err()
        }
        _ => None,
    };
    let stop = || stop.load(Ordering::Relaxed);
    let repo = match opener.open(&stop) {
        Ok(repo) => repo,
        Err(why) => return Answer::failed(why, unsaved),
    };
    let reader = &opener.reader;
    let status = task
        .status
        .then(|| git_lists::read(reader, &repo, &What::Changes, &Head::Unknown, 0, &stop));
    let head = match &status {
        Some(Ok(Data::Changes { status, .. })) => Head::of(status),
        Some(_) => Head::Unknown,
        None => task.head,
    };
    let page = task.page.map(|(id, what, want)| {
        let got = match want {
            Want::Whole(count) => {
                git_lists::read(reader, &repo, &what, &head, count, &stop).map(Got::Whole)
            }
            Want::After(tip, skip) => reader
                .log(&repo, &tip, skip, git::LOG_PAGE, &stop)
                .map(Got::After),
        };
        (id, got)
    });
    Answer {
        open: Some(Ok((repo.clone(), repo.doing()))),
        status,
        page,
        unsaved,
    }
}

/// A read under way; it stops when this is dropped.
struct Job {
    rx: Receiver<Answer>,
    stop: Arc<AtomicBool>,
    status: bool,
    page: Option<u64>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Something found out about a file on a worker, for the key that asked:
/// its disk may not answer.
struct Look {
    rx: Receiver<Outcome>,
}

/// So many workers may wait for a disk that does not answer.
const LOOKS: usize = 4;

/// A line of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    Head(&'static str, usize),
    /// An index into the items of the list.
    Item(usize),
    Note(String),
}

/// A list with its own cursor and filter.
struct Page {
    /// Tells it from every other one of this pane: an answer that comes
    /// after its list was left is dropped.
    id: u64,
    what: What,
    data: Option<Data>,
    /// Why the last read of it gave nothing; `data` is from before then.
    trouble: Option<Trouble>,
    /// Something may have changed since it was read.
    stale: bool,
    rows: Vec<Row>,
    cursor: usize,
    top: usize,
    filter: String,
}

impl Page {
    fn new(id: u64, what: What) -> Page {
        Page {
            id,
            what,
            data: None,
            trouble: None,
            stale: false,
            rows: Vec::new(),
            cursor: 0,
            top: 0,
            filter: String::new(),
        }
    }

    /// The heading under the cursor.
    fn heading(&self) -> Option<&'static str> {
        match self.rows.get(self.cursor) {
            Some(Row::Head(name, _)) => Some(name),
            _ => None,
        }
    }

    /// Does the cursor stop at row `i`? At a heading in the changes, where
    /// it stands for all that is under it.
    fn stops_at(&self, i: usize) -> bool {
        match self.rows.get(i) {
            Some(Row::Item(_)) => true,
            Some(Row::Head(..)) => self.what == What::Changes,
            _ => false,
        }
    }

    /// The items under the cursor: the one, or all below the heading.
    fn chosen(&self) -> Vec<usize> {
        let below = match self.rows.get(self.cursor) {
            Some(Row::Item(i)) => return vec![*i],
            Some(Row::Head(..)) => self.rows[self.cursor + 1..].iter(),
            _ => return Vec::new(),
        };
        below
            .map_while(|r| match r {
                Row::Item(i) => Some(*i),
                _ => None,
            })
            .collect()
    }

    /// The file `was` under the cursor goes to another part of the list: on
    /// to the next one of its part, or the one before.
    fn go_on_from(&mut self, was: &Key) {
        if self.key().as_ref() != Some(was) {
            return;
        }
        let is = |i: &usize| matches!(self.rows.get(*i), Some(Row::Item(_)));
        let near = [Some(self.cursor + 1), self.cursor.checked_sub(1)];
        if let Some(i) = near.into_iter().flatten().find(is) {
            self.cursor = i;
        }
    }

    fn put(&mut self, data: Data) {
        let here = self.key();
        self.data = Some(data);
        self.trouble = None;
        self.stale = false;
        self.build(here);
    }

    /// The item under the cursor.
    fn selected(&self) -> Option<usize> {
        match self.rows.get(self.cursor) {
            Some(Row::Item(i)) => Some(*i),
            _ => None,
        }
    }

    fn key(&self) -> Option<Key> {
        self.data.as_ref()?.key(self.selected()?)
    }

    /// The rows for the filter, the cursor on the line of `keep` if it is
    /// still there (a file in another part of the list, if need be).
    fn build(&mut self, keep: Option<Key>) {
        let heading = self.heading();
        self.rows.clear();
        let Some(data) = &self.data else {
            return;
        };
        let needle = git_lists::folded(&self.filter);
        let found: Vec<usize> = (0..data.size())
            .filter(|&i| data.matches(i, &needle))
            .collect();
        for part in found.chunk_by(|&a, &b| data.heading(a) == data.heading(b)) {
            if let Some(head) = data.heading(part[0]) {
                self.rows.push(Row::Head(head, part.len()));
            }
            self.rows.extend(part.iter().map(|&i| Row::Item(i)));
        }
        if found.is_empty() {
            self.rows.push(Row::Note(if needle.is_empty() {
                data.empty().into()
            } else if let Data::Log { list, .. } = data
                && list.more
            {
                crate::tr!(
                    "읽은 {}개에는 없음 · ↓ 이어서 읽기",
                    "Not in the {} read · ↓ reads on",
                    list.items.len()
                )
            } else {
                t("맞는 것 없음", "Nothing matches").into()
            }));
        }
        let at = |want: &dyn Fn(Key) -> bool| {
            self.rows.iter().position(|r| match r {
                Row::Item(i) => data.key(*i).is_some_and(want),
                _ => false,
            })
        };
        let found = keep.and_then(|keep| {
            at(&|key| key == keep).or_else(|| {
                at(&|key| match (&key, &keep) {
                    (Key::File(_, a), Key::File(_, b)) => a == b,
                    _ => false,
                })
            })
        });
        let found = found.or_else(|| {
            let is = |r: &Row| matches!(r, Row::Head(name, _) if heading == Some(*name));
            self.rows.iter().position(is)
        });
        self.cursor = found.unwrap_or(self.cursor.min(self.rows.len().saturating_sub(1)));
        if found.is_none() {
            self.settle();
        }
    }

    /// Put the cursor on an item.
    fn settle(&mut self) {
        let is = |i: &usize| matches!(self.rows.get(*i), Some(Row::Item(_)));
        if let Some(i) = (self.cursor..self.rows.len())
            .find(is)
            .or_else(|| (0..self.cursor).rev().find(is))
        {
            self.cursor = i;
        }
    }

    /// Move over the items by `d`; how many are left after the cursor.
    fn move_by(&mut self, d: isize) -> usize {
        let at: Vec<usize> = (0..self.rows.len()).filter(|&i| self.stops_at(i)).collect();
        let Some(last) = at.len().checked_sub(1) else {
            return 0;
        };
        let here = at.iter().position(|&i| i >= self.cursor).unwrap_or(last);
        let to = here.saturating_add_signed(d).min(last);
        self.cursor = at[to];
        last - to
    }

    fn set_filter(&mut self, filter: String) {
        let here = self.key();
        self.filter = filter;
        self.build(here);
    }

    /// Where its history starts, when it is one that was read.
    fn tip(&self) -> Option<Oid> {
        match (&self.data, &self.trouble) {
            (Some(Data::Log { tip, .. }), None) => tip.clone(),
            _ => None,
        }
    }
}

/// The lists that can be chosen, with their letters.
const TABS: [char; 4] = ['g', 'h', 'b', 's'];

pub struct GitPane {
    opener: Opener,
    job: Option<Job>,
    /// The next key drops it: what it opens would not be for that key.
    look: Option<Look>,
    /// What a [`Look`] found, for [`Self::take_late`].
    late: Option<Outcome>,
    /// The key that asked last, for what comes late.
    pub asked_by: Option<KeyCode>,
    /// It was part of a paste: what comes late starts no editor.
    pub asked_by_paste: bool,
    /// Held by each worker that looks at a file.
    looking: Arc<()>,
    /// The status is to be read again, and what else is on screen: that was
    /// asked for during a read, or the repository did not open.
    owed: bool,
    repo: Option<Repo>,
    doing: Option<Doing>,
    /// Why the repository did not open the last time: what is shown is from
    /// before then.
    trouble: Option<Trouble>,
    /// Why the yes could not be written down.
    unsaved: Option<String>,
    /// For each of [`TABS`], its list and the ones entered from it.
    tabs: [Vec<Page>; 4],
    tab: usize,
    next_id: u64,
    page: usize,
    /// Keys go into the filter.
    typing: bool,
    /// The first line shown of why there is no list, and the last one that
    /// can be.
    why_top: usize,
    why_end: usize,
    pub full: bool,
    /// The app runs a git that changes a repository: what to say of it, when
    /// it takes long.
    pub writing: Option<String>,
}

impl GitPane {
    pub fn open(reader: Arc<Reader>, dir: PathBuf, trust: Option<PathBuf>) -> Self {
        let log = What::Log {
            tip: None,
            of: String::new(),
        };
        let roots = [What::Changes, log, What::Branches, What::Stashes];
        let mut id = 0;
        let mut pane = Self {
            opener: Opener {
                reader,
                dir,
                known: false,
                trust,
                yes: None,
            },
            job: None,
            look: None,
            late: None,
            asked_by: None,
            asked_by_paste: false,
            looking: Arc::new(()),
            owed: false,
            repo: None,
            doing: None,
            trouble: None,
            unsaved: None,
            tabs: roots.map(|what| {
                id += 1;
                vec![Page::new(id, what)]
            }),
            tab: 0,
            next_id: id + 1,
            page: 10,
            typing: false,
            why_top: 0,
            why_end: 0,
            full: false,
            writing: None,
        };
        pane.read(true, None);
        pane
    }

    pub fn loading(&self) -> bool {
        self.job.is_some() || self.look.is_some()
    }

    /// What a key asked for that a worker had to find out first, once.
    pub fn take_late(&mut self) -> Option<Outcome> {
        self.late.take()
    }

    /// Is this the held key whose answer is still waited for?
    pub fn waits_for(&self, key: &KeyEvent) -> bool {
        key.kind == KeyEventKind::Repeat && self.look.is_some() && self.asked_by == Some(key.code)
    }

    /// The user went on: what an earlier key asked for is not wanted now.
    /// True when there was something.
    pub fn drop_late(&mut self) -> bool {
        self.look.take().is_some() | self.late.take().is_some()
    }

    /// Too many workers still look at files.
    fn why_no_look(&self) -> Option<Outcome> {
        (Arc::strong_count(&self.looking) > LOOKS).then(|| {
            notice(
                "앞의 파일 확인이 아직 끝나지 않음 (디스크가 느리거나 답하지 않음)",
                "Still looking at the files before (their disk is slow or does not answer)",
            )
        })
    }

    /// Find out on a worker what comes of the key just pressed.
    fn look(&mut self, find: impl FnOnce() -> Outcome + Send + 'static) -> Outcome {
        if let Some(why) = self.why_no_look() {
            return why;
        }
        let (tx, rx) = mpsc::channel();
        let looking = Arc::clone(&self.looking);
        // a thread that cannot start leaves `rx` disconnected
        let _ = std::thread::Builder::new()
            .name("hdir-git-look".into())
            .spawn(move || {
                let found = find();
                drop(looking);
                let _ = tx.send(found);
            });
        self.look = Some(Look { rx });
        Outcome::None
    }

    /// A look that ends with `out` when what is returned is dropped.
    #[cfg(test)]
    pub fn look_for_test(&mut self, out: Outcome) -> mpsc::Sender<()> {
        let (go, wait) = mpsc::channel();
        self.look(move || {
            let _ = wait.recv();
            out
        });
        go
    }

    fn tick_look(&mut self) -> bool {
        let Some(look) = &self.look else {
            return false;
        };
        let found = match look.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(found) => found,
            Err(TryRecvError::Disconnected) => {
                notice("파일을 확인하지 못함", "The file could not be looked at")
            }
        };
        self.look = None;
        self.late = Some(found);
        true
    }

    pub fn typing(&self) -> bool {
        self.typing
    }

    /// The list on screen.
    #[cfg(test)]
    pub(crate) fn filter(&self) -> &str {
        &self.here().filter
    }

    fn here(&self) -> &Page {
        self.tabs[self.tab].last().expect("a tab has its own list")
    }

    fn here_mut(&mut self) -> &mut Page {
        self.tabs[self.tab]
            .last_mut()
            .expect("a tab has its own list")
    }

    fn status(&self) -> Option<&Status> {
        match &self.tabs[0][0].data {
            Some(Data::Changes { status, .. }) => Some(status),
            _ => None,
        }
    }

    /// The commit checked out, as far as it is known now.
    fn checked_out(&self) -> Head {
        match self.status() {
            // (a status that failed since then says nothing of now)
            Some(status) if self.tabs[0][0].trouble.is_none() => Head::of(status),
            _ => Head::Unknown,
        }
    }

    /// Why the list on screen is not there, or old.
    fn why(&self) -> Option<&Trouble> {
        self.trouble.as_ref().or(self.here().trouble.as_ref())
    }

    /// Read again what changes. One read at a time: asked for during one, it
    /// follows that one, which may have looked before the change.
    pub fn reload(&mut self) {
        if self.job.is_some() {
            self.owed = true;
        } else {
            self.read(true, None);
        }
    }

    /// The user said yes to the settings `seal` of the repository `own`.
    pub fn trust(&mut self, own: PathBuf, seal: Seal) {
        self.opener.yes = Some(seal.clone());
        self.unsaved = None;
        self.read(true, Some((own, seal)));
    }

    /// Read the list on screen, and the status when asked to.
    fn read(&mut self, status: bool, yes: Option<(PathBuf, Seal)>) {
        let page = self.here();
        let changes = page.what == What::Changes;
        // the files of a commit stay what they are
        let kept = matches!(page.data, Some(Data::Files(Some(_)))) && page.trouble.is_none();
        // as much as there was, so that the cursor finds its commit again
        let held = match &page.data {
            Some(Data::Log { list, .. }) => list.items.len(),
            _ => 0,
        };
        let count = held.div_ceil(git::LOG_PAGE).max(1) * git::LOG_PAGE;
        let task = Task {
            yes,
            status: status || changes,
            page: (!changes && !kept).then(|| (page.id, page.what.clone(), Want::Whole(count))),
            head: self.checked_out(),
        };
        self.owed &= !task.status;
        self.start(task);
    }

    fn start(&mut self, task: Task) {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (opener, stopped) = (self.opener.clone(), Arc::clone(&stop));
        let (status, page) = (task.status, task.page.as_ref().map(|(id, ..)| *id));
        // a thread that cannot start leaves `rx` disconnected
        let _ = std::thread::Builder::new()
            .name("hdir-git".into())
            .spawn(move || {
                let _ = tx.send(work(&opener, task, &stopped));
            });
        self.job = Some(Job {
            rx,
            stop,
            status,
            page,
        });
    }

    /// Another list is on screen: read it if need be, and leave off reading
    /// one that is not (the status goes on: every list needs what it tells).
    fn visit(&mut self) {
        self.typing = false;
        self.why_top = 0;
        let here = self.here().id;
        if self
            .job
            .as_ref()
            .is_some_and(|job| !job.status && job.page != Some(here))
        {
            self.job = None;
        }
        // what failed is tried again, and says so until there is an answer
        let page = self.here_mut();
        page.stale |= page.trouble.is_some();
        // (a repository that asks first is not opened by going around in it)
        if self.job.is_none() && self.owed && !self.asks() {
            self.read(true, None);
        } else {
            self.catch_up();
        }
    }

    /// Read what is on screen, when it was not or has to be again.
    fn catch_up(&mut self) {
        if self.job.is_some() || self.trouble.is_some() {
            return;
        }
        let page = self.here();
        if page.stale || page.data.is_none() && page.trouble.is_none() {
            self.read(false, None);
        }
    }

    /// Take what the worker sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        self.tick_look() | self.tick_job()
    }

    fn tick_job(&mut self) -> bool {
        let Some(job) = &self.job else {
            return false;
        };
        let answer = match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(answer) => answer,
            Err(TryRecvError::Disconnected) => {
                let why = || Trouble::Failed(t("읽기가 중단됨", "reading was interrupted").into());
                Answer {
                    open: None,
                    status: job.status.then(|| Err(why())),
                    page: job.page.map(|id| (id, Err(why()))),
                    unsaved: None,
                }
            }
        };
        self.job = None;
        self.why_top = 0;
        let again = std::mem::take(&mut self.owed);
        if answer.unsaved.is_some() {
            self.unsaved = answer.unsaved;
        }
        match answer.open {
            None => {}
            Some(Ok((repo, doing))) => {
                self.trouble = None;
                self.opener.dir.clone_from(&repo.top);
                self.opener.known = true;
                self.repo = Some(repo);
                self.doing = doing;
            }
            // the lists from before stay, dimmed
            Some(Err(why)) => {
                self.trouble = Some(why);
                self.owed = true;
            }
        }
        if let Some(status) = answer.status {
            match status {
                Ok(data) => self.tabs[0][0].put(data),
                Err(why) => {
                    let page = &mut self.tabs[0][0];
                    page.trouble = Some(why);
                    page.stale = false;
                }
            }
            let head = self.checked_out();
            for page in self.tabs.iter_mut().skip(1).flatten() {
                let same = page.tip().is_some_and(|tip| head == Head::At(tip));
                page.stale = page.trouble.is_some() || !same && !page.what.is_fixed();
            }
        }
        if let Some((id, got)) = answer.page
            && let Some(page) = self.tabs.iter_mut().flatten().find(|p| p.id == id)
        {
            page.stale = false;
            match got {
                Ok(Got::Whole(data)) => page.put(data),
                Ok(Got::After(next)) => {
                    let here = page.key();
                    if let Some(Data::Log { list, .. }) = &mut page.data {
                        list.items.extend(next.items);
                        list.more = next.more;
                    }
                    page.build(here);
                }
                Err(why) => page.trouble = Some(why),
            }
        }
        // the parent is not here: once it was fetched, the history above
        // knows it
        if let [.., above, last] = &mut self.tabs[self.tab][..]
            && matches!(last.data, Some(Data::Files(None)))
        {
            above.stale = true;
        }
        if again {
            self.read(true, None);
        } else {
            self.catch_up();
        }
        true
    }

    /// Enter asks whether to open the repository all the same.
    pub fn asks(&self) -> bool {
        matches!(&self.trouble, Some(Trouble::Settings(r)) if r.ask.is_some())
    }

    /// How many items are listed.
    #[cfg(test)]
    pub fn rows_for_test(&self) -> usize {
        let items = self.here().rows.iter();
        items.filter(|r| matches!(r, Row::Item(_))).count()
    }

    /// As if git had more to tell than was read.
    #[cfg(test)]
    pub fn partial_for_test(&mut self, away: usize) {
        if let Some(Data::Changes {
            status, left_out, ..
        }) = &mut self.tabs[0][0].data
        {
            status.cut = true;
            *left_out = away;
        }
    }

    fn move_by(&mut self, d: isize) {
        // a reason longer than its room is read first, then the list
        let to = self.why_top.saturating_add_signed(d).min(self.why_end);
        if to != self.why_top {
            self.why_top = to;
            return;
        }
        let left = self.here_mut().move_by(d);
        if d > 0 && left <= self.page {
            self.read_on();
        }
    }

    /// Near the end of a history: the next of it. (Only as a key goes down,
    /// so that a filter nothing matches does not read all of it.)
    fn read_on(&mut self) {
        let page = self.here();
        let Some(Data::Log {
            tip: Some(tip),
            list,
        }) = &page.data
        else {
            return;
        };
        if !list.more || self.job.is_some() || self.why().is_some() {
            return;
        }
        let want = Want::After(tip.clone(), list.items.len());
        let task = Task {
            yes: None,
            status: false,
            page: Some((page.id, page.what.clone(), want)),
            head: Head::Unknown,
        };
        self.start(task);
    }

    /// Show the list of the letter `tab`; pressed again, the one that the
    /// others were entered from.
    #[cfg(test)]
    pub fn tab_index(&self) -> usize {
        self.tab
    }

    pub fn choose(&mut self, tab: usize) {
        if tab == self.tab {
            self.tabs[tab].truncate(1);
        }
        self.tab = tab;
        self.visit();
    }

    fn go_into(&mut self, what: What) {
        let id = self.next_id;
        self.next_id += 1;
        self.tabs[self.tab].push(Page::new(id, what));
        self.visit();
    }

    /// Enter: the diff of a file, what is in the line, or the question when
    /// the repository is not open.
    fn enter(&mut self) -> Outcome {
        match self.why() {
            Some(Trouble::Settings(refused)) if refused.ask.is_some() => {
                return Outcome::AskTrust(refused.clone());
            }
            Some(why) => return Outcome::Notice(why.text()),
            None => {}
        }
        let page = self.here();
        let (Some(i), Some(data)) = (page.selected(), &page.data) else {
            return Outcome::None;
        };
        let into = match data {
            Data::Changes { status, .. } => {
                let item = &status.items[i];
                if item.folder {
                    return notice(
                        "추적하지 않는 폴더: o로 패널에서 열기",
                        "An untracked folder: o shows it in the panel",
                    );
                }
                return self.diff(item.change.clone(), crate::git_diff::sides(item.section));
            }
            Data::Files(Some(list)) => {
                return self.diff(list.items[i].clone(), page.what.sides());
            }
            Data::Files(None) => return Outcome::None,
            Data::Log { list, .. } => What::Commit(list.items[i].clone()),
            Data::Branches(list) => What::Log {
                tip: Some(list.items[i].oid.clone()),
                of: list.items[i].name.clone(),
            },
            Data::Stashes(list) => What::Stash(list.items[i].clone()),
        };
        self.go_into(into);
        Outcome::None
    }

    /// The top of the repository, once it was read.
    pub fn top(&self) -> Option<&PathBuf> {
        self.repo.as_ref().map(|repo| &repo.top)
    }

    /// Opens the repository, for a worker.
    pub fn opens(&self) -> impl Fn(Stop) -> Result<Repo, Trouble> + Send + 'static + use<> {
        let opener = self.opener.clone();
        move |stop| opener.open(stop)
    }

    /// `t`: stage what is under the cursor, or take it back.
    fn toggle(&self) -> Taken {
        if let Some(why) = self.not_now() {
            return Taken::Out(why);
        }
        let page = self.here();
        self.stage(page.chosen(), page.heading().is_some())
    }

    /// `a`: stage every tracked file that is shown. What is not tracked is
    /// staged from its line or heading: a secret gets in too easily.
    fn stage_all(&self) -> Taken {
        if let Some(why) = self.not_now() {
            return Taken::Out(why);
        }
        let Some(status) = self.status() else {
            return Taken::Out(self.nothing_here());
        };
        let changed: Vec<usize> = self
            .here()
            .rows
            .iter()
            .filter_map(|r| match r {
                Row::Item(i) if status.items[*i].section == Section::Changed => Some(*i),
                _ => None,
            })
            .collect();
        if changed.is_empty() {
            return Taken::Out(notice(
                "stage할 바뀐 파일이 없음 (추적 안 하는 파일은 그 줄이나 제목에서 t)",
                "No changed file to stage (an untracked one: t on its line or heading)",
            ));
        }
        self.stage(changed, true)
    }

    /// The folder is in no repository: there is nothing to list.
    pub fn has_no_repository(&self) -> bool {
        matches!(self.why(), Some(Trouble::NotRepo))
    }

    /// `n`: a repository from an address. Also where there is none yet.
    fn clone_one(&self) -> Outcome {
        match self.why() {
            _ if self.writing.is_some() => notice(
                "앞의 일이 아직 끝나지 않음 (Esc 멈춤)",
                "The one before has not ended (Esc stops it)",
            ),
            Some(why @ Trouble::NoGit) => Outcome::Notice(why.text()),
            _ => Outcome::AskClone,
        }
    }

    /// `m`: something with the remote.
    fn talk(&self) -> Outcome {
        self.not_now().unwrap_or(Outcome::AskTalk)
    }

    /// `c`: read what a commit would hold, for its form.
    fn commit(&self) -> Outcome {
        match self.not_now() {
            Some(why) => why,
            None => Outcome::Write(Box::new(Order::commit(None))),
        }
    }

    /// Why nothing can be staged now: the list is not one of files to stage,
    /// or not what it says.
    fn not_now(&self) -> Option<Outcome> {
        if self.here().what != What::Changes {
            return Some(notice(
                "stage와 커밋은 변경 목록(g)에서만 됨",
                "Staging and commits only in the changes (g)",
            ));
        }
        self.not_yet()
    }

    /// The stash under the cursor. `Err`: why nothing is done with it now.
    fn stash(&self) -> Result<&git::Stash, Outcome> {
        if let Some(why) = self.not_yet() {
            return Err(why);
        }
        let page = self.here();
        match (page.selected(), &page.data) {
            (Some(i), Some(Data::Stashes(list))) => Ok(&list.items[i]),
            _ => Err(self.nothing_here()),
        }
    }

    /// What a key for a line says where there is none.
    fn nothing_here(&self) -> Outcome {
        if self.job.is_some() && self.here().data.is_none() {
            return notice(
                "목록을 읽는 중: 잠시 뒤에 다시",
                "The list is being read: again in a moment",
            );
        }
        notice("커서에 항목이 없음", "Nothing under the cursor")
    }

    /// The changes under the cursor, or below the heading: ask to discard them.
    fn discard_changes(&self) -> Taken {
        if let Some(why) = self.not_yet() {
            return Taken::Out(why);
        }
        let page = self.here();
        let Some(Data::Changes { status, .. }) = &page.data else {
            return Taken::Out(Outcome::None);
        };
        let chosen = page.chosen();
        let mut refusal = None;
        for &i in &chosen {
            match git_discard::refusal(&status.items[i]) {
                Some(why) => refusal = Some(why),
                None => return Taken::Discard(chosen),
            }
        }
        Taken::Out(match refusal {
            Some(why) => Outcome::Notice(why),
            None => self.nothing_here(),
        })
    }

    /// `d`: drop the stash under the cursor, or discard changes.
    fn discard(&self) -> Taken {
        if self.here().what == What::Changes {
            return self.discard_changes();
        }
        Taken::Out(self.drop_stash())
    }

    fn drop_stash(&self) -> Outcome {
        if self.here().what != What::Stashes {
            return notice(
                "버리기는 변경(g)과 stash(s) 목록에서만 됨",
                "Only changes (g) and stashes (s) can be discarded",
            );
        }
        match self.stash() {
            Ok(stash) => Outcome::AskDrop(Box::new(stash.clone())),
            Err(why) => why,
        }
    }

    /// `a` in the stashes: put the changes away.
    fn new_stash(&self) -> Outcome {
        if let Some(why) = self.not_yet() {
            return why;
        }
        let Some(status) = self.status() else {
            return self.nothing_here();
        };
        let new = |i: &git::Item| i.section == Section::Untracked;
        if status.items.is_empty() && !status.cut {
            return notice("stash에 넣을 변경이 없음", "No changes to stash");
        }
        Outcome::AskStash(status.cut || status.items.iter().any(new))
    }

    /// `u`: check out the branch under the cursor, or take the stash out.
    fn switch(&self) -> Outcome {
        if self.here().what == What::Stashes {
            return match self.stash() {
                Ok(stash) => {
                    let act = Act::Take(stash.clone());
                    Outcome::Write(Box::new(Order::stash(act)))
                }
                Err(why) => why,
            };
        }
        if self.here().what != What::Branches {
            return notice(
                "브랜치 전환은 브랜치 목록(b), 꺼내기는 stash 목록(s)에서만 됨",
                "Switch in the branches (b), take out in the stashes (s)",
            );
        }
        if let Some(why) = self.not_yet() {
            return why;
        }
        let page = self.here();
        let (Some(i), Some(Data::Branches(list))) = (page.selected(), &page.data) else {
            return self.nothing_here();
        };
        let branch = &list.items[i];
        match git_switch::refusal(branch) {
            Some(why) => Outcome::Notice(why),
            None => Outcome::Write(Box::new(Order::switch(To::Branch(branch.clone())))),
        }
    }

    /// `a` in the branches: a new one, from the commit checked out.
    fn new_branch(&self) -> Outcome {
        if let Some(why) = self.not_yet() {
            return why;
        }
        let from = self.status().and_then(|status| status.branch.clone());
        Outcome::AskBranch(from.unwrap_or_else(|| "HEAD".into()))
    }

    /// Why nothing can be changed now, whatever the list is of.
    fn not_yet(&self) -> Option<Outcome> {
        if self.writing.is_some() {
            return Some(notice(
                "앞의 일이 아직 끝나지 않음 (Esc 멈춤)",
                "The one before has not ended (Esc stops it)",
            ));
        }
        if let Some(why) = self.why() {
            return Some(Outcome::Notice(why.text()));
        }
        (self.job.is_some() || self.owed || self.here().stale || self.here().data.is_none()).then(
            || {
                notice(
                    "목록을 읽는 중: 잠시 뒤에 다시",
                    "The list is being read: again in a moment",
                )
            },
        )
    }

    /// Whether these changes can be staged or taken back together, decided
    /// without copying any. `group`: submodules are left out.
    fn stage(&self, chosen: Vec<usize>, group: bool) -> Taken {
        let Some(Data::Changes { status, .. }) = &self.here().data else {
            return Taken::Out(Outcome::None);
        };
        let Some(&first) = chosen.first() else {
            return Taken::Out(self.nothing_here());
        };
        let verb = match status.items[first].section {
            Section::Staged => Verb::Unstage,
            _ => Verb::Stage,
        };
        let mut refused = chosen
            .iter()
            .filter_map(|&i| git_do::refusal(&status.items[i]));
        let refusal = refused.next();
        let none_left = || {
            chosen
                .iter()
                .all(|&i| git_do::refusal(&status.items[i]).is_some())
        };
        match refusal {
            Some(why) if !group || none_left() => Taken::Out(Outcome::Notice(why)),
            _ => Taken::Stage {
                verb,
                chosen,
                group,
            },
        }
    }

    /// What a key does with what [`GitPane::line_key`] found: here the items
    /// are copied.
    fn carry(&self, taken: Taken) -> Outcome {
        let data = &self.here().data;
        let (chosen, verb, group) = match taken {
            Taken::Out(out) => return out,
            Taken::Stage {
                verb,
                chosen,
                group,
            } => (chosen, Some(verb), group),
            Taken::Discard(chosen) => (chosen, None, self.here().heading().is_some()),
        };
        let Some(Data::Changes { status, stamps, .. }) = data else {
            return Outcome::None;
        };
        let refused = |item: &git::Item| match verb {
            Some(_) => group && git_do::refusal(item).is_some(),
            None => git_discard::refusal(item).is_some(),
        };
        let items: Vec<_> = chosen
            .iter()
            .filter(|&&i| !refused(&status.items[i]))
            .map(|&i| (status.items[i].clone(), stamps.get(i).cloned().flatten()))
            .collect();
        // (below a heading: the others stay as they are)
        let skipped = chosen.len() - items.len();
        let order = match verb {
            Some(verb) => Order {
                items,
                ..Order::of(verb)
            },
            None => Order::discard(items),
        };
        Outcome::Write(Box::new(Order {
            skipped,
            partial: group && status.cut,
            ..order
        }))
    }

    /// `order` was carried out here: the cursor goes on to the next file.
    pub fn go_on(&mut self, order: &Order) {
        if let [(item, _)] = &order.items[..] {
            let was = Key::File(Some(item.section), item.change.path.clone());
            self.tabs[0][0].go_on_from(&was);
        }
    }

    fn diff(&self, change: git::Change, sides: [String; 2]) -> Outcome {
        let opener = self.opener.clone();
        let open = move |stop: &dyn Fn() -> bool| opener.open(stop);
        let reader = Arc::clone(&self.opener.reader);
        Outcome::Diff(Box::new(crate::git_diff::view(reader, open, change, sides)))
    }

    /// Where the selected file is on this computer.
    fn file(&self) -> Result<(usize, PathBuf), Outcome> {
        if let Some(why) = self.why() {
            return Err(Outcome::Notice(why.text()));
        }
        let page = self.here();
        let (Some(i), Some(repo)) = (page.selected(), &self.repo) else {
            return Err(self.nothing_here());
        };
        let Some(change) = page.data.as_ref().and_then(|d| d.change(i)) else {
            return Err(notice(
                "파일 목록에서만 됨: Enter로 들어가기",
                "Only in a list of files: Enter goes there",
            ));
        };
        match git::on_disk(&repo.top, &change.path) {
            Some(path) => Ok((i, path)),
            None => Err(notice(
                "이 컴퓨터에서 쓸 수 없는 파일 이름",
                "A file name this computer cannot use",
            )),
        }
    }

    fn go(&self) -> Outcome {
        match self.file() {
            Ok((_, path)) => Outcome::GoTo(path),
            Err(out) => out,
        }
    }

    /// The file `e` would edit, or why none.
    fn to_edit(&self) -> Result<(Repo, PathBuf), Outcome> {
        if self.here().what != What::Changes {
            return Err(notice(
                "편집은 변경 목록에서만 됨",
                "Edit only in the changes",
            ));
        }
        let (i, path) = self.file()?;
        let (Some(status), Some(repo)) = (self.status(), &self.repo) else {
            return Err(self.nothing_here());
        };
        let item = &status.items[i];
        if item.folder || item.change.is_submodule() {
            Err(notice("폴더는 편집할 수 없음", "A folder cannot be edited"))
        } else if item.change.new == Side::None || git_lists::gone_since(status, item) {
            Err(notice("지워진 파일", "The file is deleted"))
        } else {
            match self.why_no_look() {
                Some(why) => Err(why),
                None => Ok((repo.clone(), path)),
            }
        }
    }

    fn edit(&mut self) -> Outcome {
        match self.to_edit() {
            Ok((repo, path)) => self.look(move || match leads_away(&repo, &path) {
                Some(to) => Outcome::EditAway(path, to),
                None => Outcome::Edit(path),
            }),
            Err(out) => out,
        }
    }

    /// What a key of the lists asks for, or why it does nothing: nothing is
    /// changed by finding out.
    fn line_key(&self, code: KeyCode) -> Option<Taken> {
        use Taken::Out;
        Some(match code {
            KeyCode::Char('o') => Out(self.go()),
            KeyCode::Char('t' | ' ') | KeyCode::F(2) => self.toggle(),
            KeyCode::Char('a') | KeyCode::F(7) => match self.here().what {
                What::Branches => Out(self.new_branch()),
                What::Stashes => Out(self.new_stash()),
                _ => self.stage_all(),
            },
            KeyCode::Char('u') => Out(self.switch()),
            KeyCode::Char('d') | KeyCode::F(8) | KeyCode::Delete => self.discard(),
            KeyCode::Char('c') => Out(self.commit()),
            KeyCode::Char('m') => Out(self.talk()),
            KeyCode::Char('n') => Out(self.clone_one()),
            _ => return None,
        })
    }

    /// Why a command of the leader menu does nothing now. `git_runs`: a git
    /// the app started has not ended.
    pub fn why_not(&self, cmd: Cmd, git_runs: bool) -> Option<String> {
        let taken = match cmd {
            Cmd::Action(Action::ShowFolder) => Taken::Out(self.go()),
            Cmd::Action(Action::Edit) | Cmd::Key(4) | Cmd::Letter('e') => {
                Taken::Out(self.to_edit().err()?)
            }
            _ => self.line_key(cmd.key_code()?)?,
        };
        match taken {
            // as the app shows it
            Taken::Out(Outcome::Notice(why)) => Some(sanitize(&why)),
            Taken::Out(Outcome::Write(_) | Outcome::AskClone)
            | Taken::Stage { .. }
            | Taken::Discard(_)
                if git_runs =>
            {
                Some(before_runs().into())
            }
            _ => None,
        }
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        self.drop_late();
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if self.typing
            && let Some(out) = self.typing_key(&key, plain)
        {
            return out;
        }
        // a key that ended the typing is the pane's again
        let own = if !self.typing && plain {
            self.command_key(&key)
        } else {
            None
        };
        match own {
            Some(out) => out,
            None => km
                .lookup(Context::Panel, &key)
                .map_or(Outcome::None, |action| self.act(action)),
        }
    }

    /// Keys while the filter is being typed; `None`: not a key of the input.
    fn typing_key(&mut self, key: &KeyEvent, plain: bool) -> Option<Outcome> {
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                self.here_mut().set_filter(String::new());
            }
            KeyCode::Enter => self.typing = false,
            KeyCode::Backspace => {
                let mut filter = self.here().filter.clone();
                if filter.pop().is_none() {
                    self.typing = false;
                }
                self.here_mut().set_filter(filter);
            }
            KeyCode::Char(c) if plain && !c.is_control() => {
                let filter = format!("{}{c}", self.here().filter);
                self.here_mut().set_filter(filter);
            }
            code => {
                return crate::toolwin::end_typing(&mut self.typing, code).then_some(Outcome::None);
            }
        }
        Some(Outcome::None)
    }

    /// The keys of the pane itself.
    fn command_key(&mut self, key: &KeyEvent) -> Option<Outcome> {
        let out = match key.code {
            KeyCode::Enter => self.enter(),
            KeyCode::Char('e') | KeyCode::F(4) => self.edit(),
            KeyCode::Char('/') => self.act(Action::Filter),
            KeyCode::Char('r') | KeyCode::F(5) => {
                self.reload();
                Outcome::None
            }
            KeyCode::Char('f') => {
                self.full = !self.full;
                Outcome::None
            }
            KeyCode::Char('q') => Outcome::Close,
            code @ (KeyCode::Char('o' | 't' | ' ' | 'a' | 'u' | 'd' | 'c' | 'm' | 'n')
            | KeyCode::F(2 | 7 | 8)
            | KeyCode::Delete) => {
                return self.line_key(code).map(|k| self.carry(k));
            }
            KeyCode::Char(c @ ('[' | ']')) => {
                let (n, by) = (TABS.len(), if c == ']' { 1 } else { TABS.len() - 1 });
                self.choose((self.tab + by) % n);
                Outcome::None
            }
            KeyCode::Char(c) => {
                self.choose(TABS.iter().position(|tab| *tab == c)?);
                Outcome::None
            }
            KeyCode::Esc => self.back(),
            _ => return None,
        };
        Some(out)
    }

    /// One step back: a git that takes long, the filter, the list entered,
    /// the full screen, the pane.
    fn back(&mut self) -> Outcome {
        if self.says_writing().is_some() {
            return Outcome::AskStop;
        }
        if !self.here().filter.is_empty() {
            self.here_mut().set_filter(String::new());
        } else if self.entered() {
            self.tabs[self.tab].pop();
            self.visit();
        } else {
            return Outcome::Close;
        }
        Outcome::None
    }

    /// What to say of a git that changes the repository: nothing while it has
    /// only begun, most are over at once.
    fn says_writing(&self) -> Option<&str> {
        self.writing.as_deref().filter(|text| !text.is_empty())
    }

    fn entered(&self) -> bool {
        self.tabs[self.tab].len() > 1
    }

    /// A panel-context action (a key's, or a leader menu entry's).
    pub fn act(&mut self, action: Action) -> Outcome {
        self.drop_late();
        match action {
            Action::CursorUp => self.move_by(-1),
            Action::CursorDown => self.move_by(1),
            Action::PageUp => self.move_by(-(self.page.max(1) as isize)),
            Action::PageDown => self.move_by(self.page.max(1) as isize),
            Action::Home => self.move_by(isize::MIN / 2),
            Action::End => self.move_by(isize::MAX / 2),
            Action::Enter => return self.enter(),
            Action::Edit => return self.edit(),
            Action::ShowFolder => return self.go(),
            Action::Filter => self.typing = true,
            Action::Quit | Action::Git => return Outcome::Close,
            Action::Cancel => return self.back(),
            _ => {}
        }
        Outcome::None
    }
}

/// Where the link `path` leads, when that is none of the repository's files
/// (git's own are not). Blocking: where it leads may not answer.
fn leads_away(repo: &Repo, path: &std::path::Path) -> Option<PathBuf> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        return None;
    }
    if std::fs::canonicalize(path).is_err() {
        // to nothing, or to where only its own words tell
        return Some(std::fs::read_link(path).unwrap_or_default());
    }
    let real = crate::cloud::resolved(path);
    let inside = real.starts_with(crate::cloud::resolved(&repo.top))
        && !real.starts_with(crate::cloud::resolved(&repo.own));
    (!inside).then_some(real)
}

fn doing_name(doing: Doing) -> &'static str {
    match doing {
        Doing::Merge => t("병합 중", "merging"),
        Doing::Rebase => t("rebase 중", "rebasing"),
        Doing::CherryPick => t("cherry-pick 중", "cherry-picking"),
        Doing::Revert => t("revert 중", "reverting"),
        Doing::Bisect => t("bisect 중", "bisecting"),
    }
}

impl GitPane {
    /// The branch, and how far it is from its upstream.
    fn head(&self) -> Option<String> {
        let st = self.status()?;
        let mut text = match (&st.branch, &st.head) {
            (Some(branch), Some(_)) => branch.clone(),
            (Some(branch), None) => {
                crate::tr!("{branch} (첫 커밋 전)", "{branch} (no commits yet)")
            }
            (None, Some(oid)) => {
                crate::tr!("HEAD 분리됨 {}", "detached HEAD {}", oid.short())
            }
            (None, None) => "HEAD".into(),
        };
        if let Some((ahead, behind)) = st.ahead_behind {
            text += &format!(" ↑{ahead} ↓{behind}");
        }
        if let Some(doing) = self.doing {
            text += &format!(" · {}", doing_name(doing));
        }
        Some(text)
    }

    /// The pane's title: what matters first, where a narrow window keeps it.
    fn title(&self) -> String {
        let mut title = " Git".to_string();
        if let Some(name) = self.repo.as_ref().and_then(|r| r.top.file_name()) {
            title += &format!(" · {}", name.to_string_lossy());
        }
        // (before the branch, whose name can be long)
        let filter = &self.here().filter;
        if !filter.is_empty() {
            title += &format!(" · /{filter}");
        }
        if let Some(head) = self.head() {
            title += &format!(" · {head}");
        }
        if self.loading() {
            title += t(" · 읽는 중", " · loading");
        }
        sanitize(&title)
    }

    /// The lists to choose from, the one on screen in brackets; in one that
    /// was entered, the way to it.
    fn tab_line(&self, width: usize) -> String {
        if self.entered() {
            let mut way: Vec<String> = self.tabs[self.tab]
                .iter()
                .map(|page| sanitize(&page.what.crumb()))
                .collect();
            if let [first, of, last] = &mut way[..] {
                // the hash at least, and a bit of what it says
                let taken = first.width() + last.width().min(12) + 7;
                *of = crate::dialog::middle(of, width.saturating_sub(taken).max(8));
            }
            return format!(" {}", way.join(" › "));
        }
        let line = |letters: bool, counts: bool| {
            let tab = |(i, letter): (usize, char)| {
                let page = &self.tabs[i][0];
                let mut name = page.what.crumb();
                if letters {
                    name = format!("{letter} {name}");
                }
                match &page.data {
                    // (that of the history only says how much was read)
                    Some(data) if counts && !matches!(data, Data::Log { .. }) => {
                        name += &format!(" {}", data.count());
                    }
                    _ => {}
                }
                if i == self.tab {
                    format!("[{name}]")
                } else {
                    format!(" {name} ")
                }
            };
            TABS.into_iter().enumerate().map(tab).collect::<String>()
        };
        [(true, true), (true, false), (false, true)]
            .into_iter()
            .map(|(letters, counts)| line(letters, counts))
            .find(|line| line.width() <= width)
            .unwrap_or_else(|| line(false, false))
    }

    fn row_line(&self, row: &Row, width: usize) -> String {
        match row {
            Row::Head(name, n) => fit_width(&format!(" ── {name} ({n}) ──"), width),
            Row::Note(text) => fit_width(&format!(" {text}"), width),
            Row::Item(i) => {
                let data = self.here().data.as_ref();
                data.map_or_else(String::new, |d| d.line(*i, width))
            }
        }
    }

    /// The line under the list: what is under the cursor.
    fn detail(&self, width: usize) -> String {
        if let Some(text) = self.says_writing() {
            return text.into();
        }
        if self.why_end > 0 {
            return crate::tr!(
                "↑↓ 까닭 모두 보기 ({}/{})",
                "↑↓ read all of the reason ({}/{})",
                self.why_top + 1,
                self.why_end + 1
            );
        }
        let page = self.here();
        match (&page.data, page.selected()) {
            (Some(data), Some(i)) => data.detail(i, width),
            _ => match page.heading() {
                Some(name) => {
                    let n = page.chosen().len();
                    crate::tr!("{name} {n}개 모두", "{name}: all {n}")
                }
                None => String::new(),
            },
        }
    }

    /// What is told above the list: why it is not there or old, what to do,
    /// that a yes was not kept, and what the list lacks. Whether it is
    /// trouble comes with it.
    fn told(&self, width: usize) -> Vec<(bool, String)> {
        let room = width.saturating_sub(2);
        let mut said = Vec::new();
        if let Some(why) = self.why() {
            said.push((true, why.text()));
            if self.asks() {
                let text = t("Enter: 믿고 열기 (물어봄)", "Enter: open it anyway (asks)");
                said.push((true, text.into()));
            }
        }
        if self.has_no_repository() {
            let text = t(
                "n: 주소에서 저장소 받기 (clone)",
                "n: get a repository from an address (clone)",
            );
            said.push((false, text.into()));
        }
        if let Some(why) = &self.unsaved {
            said.push((
                false,
                crate::tr!(
                    "이번에만 열림, 기록하지 못함: {why}",
                    "Open this time only, the answer was not kept: {why}"
                ),
            ));
        }
        let page = self.here();
        if let Some(data) = &page.data {
            said.extend(data.notes(&page.what).into_iter().map(|n| (false, n)));
        }
        let lines = |(bad, text): (bool, String)| {
            crate::cleanup_view::wrap(&sanitize(&text), room)
                .into_iter()
                .map(move |l| (bad, l))
        };
        said.into_iter().flat_map(lines).collect()
    }

    /// The key hint for the footer. `menu`: the leader key, when there is one.
    pub fn hint(&self, width: usize, menu: Option<char>) -> String {
        let what = &self.here().what;
        let asks = self.asks();
        let changes = *what == What::Changes;
        // (the rank, the key, what it does)
        let mut items: Vec<(u8, &str, &str)> = Vec::new();
        if self.has_no_repository() {
            items.extend([
                (1, "n", "clone"),
                (8, "f", t("전체", "full")),
                (14, "r", t("새로고침", "reload")),
            ]);
            return self.hint_of(items, width, menu);
        }
        match what {
            // nothing is written before the repository is trusted
            _ if asks => {}
            What::Branches => items.extend([
                (1, "u", t("전환", "switch")),
                (6, "a", t("새 브랜치", "new branch")),
            ]),
            What::Stashes => items.extend([
                (1, "u", t("꺼내기", "take out")),
                (5, "a", t("넣기", "stash")),
                (6, "d", t("버리기", "drop")),
            ]),
            _ => {}
        }
        let page = self.here();
        if asks {
            items.push((1, "Enter", t("믿고 열기", "open anyway")));
        } else if !(changes && page.heading().is_some()) {
            items.push((7, "Enter", what.enter_name()));
        }
        if changes && !asks {
            let first = page.chosen().first().copied();
            let section = first.and_then(|i| page.data.as_ref()?.item(i));
            let verb = match section.map(|item| item.section) {
                Some(Section::Staged) => t("stage 빼기", "unstage"),
                _ => "stage",
            };
            items.push((4, "t", verb));
            items.push((6, "a", t("모두 stage", "stage all")));
            items.push((2, "c", t("커밋", "commit")));
            items.push((3, "m", t("원격", "remote")));
        }
        items.push((8, "f", t("전체", "full")));
        items.push((11, "[ ]", t("목록", "lists")));
        if !asks && matches!(what, What::Changes | What::Commit(_) | What::Stash(_)) {
            items.push((12, "o", t("패널에서 보기", "show in panel")));
        }
        if changes && !asks {
            items.push((9, "d", t("버리기", "discard")));
            items.push((10, "e", t("편집", "edit")));
        }
        items.push((13, "/", t("거르기", "filter")));
        items.push((14, "r", t("새로고침", "reload")));
        items.push((15, "n", "clone"));
        self.hint_of(items, width, menu)
    }

    /// `items`, the menu's key first and the way out last.
    fn hint_of(&self, items: Vec<(u8, &str, &str)>, width: usize, menu: Option<char>) -> String {
        let mut items: Vec<_> = (items.into_iter())
            .map(|(rank, key, what)| (rank, key.to_string(), what))
            .collect();
        if let Some(c) = menu {
            items.insert(0, (5, c.to_string(), t("메뉴", "menu")));
        }
        // leaving comes last on the screen
        items.push((0, "Esc".into(), self.way_out_to()));
        crate::toolwin::hint_line(&items, width, false)
    }

    /// What Esc does ([`Self::back`]), the part of the hint that always
    /// stays.
    pub fn way_out(&self) -> String {
        format!("Esc {}", self.way_out_to())
    }

    fn way_out_to(&self) -> &'static str {
        if self.says_writing().is_some() {
            t("멈춤", "stop")
        } else if !self.here().filter.is_empty() {
            t("거르기 끔", "clear filter")
        } else if self.entered() {
            t("위로", "up")
        } else {
            t("닫기", "close")
        }
    }
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut GitPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let room = usize::from(area.width).saturating_sub(3);
    let title = fit_width(&pane.title(), room);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border)
        .title(Line::styled(format!("{} ", title.trim_end()), border))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    // on a low screen the keys stay, an item, the first line above the
    // list; then the line of the item, the rule, and the names of the lists
    let height = usize::from(inner.height);
    let told = pane.told(w);
    // (of two lines one is the keys: the other says why, if there is a why)
    let listed = usize::from(!pane.here().rows.is_empty() && (height > 2 || pane.why().is_none()));
    let must = 1 + listed + told.len().min(1);
    let (detail, rule, tabs) = (height > must, height > must + 1, height > must + 4);
    let room =
        height.saturating_sub(1 + usize::from(detail) + usize::from(rule) + usize::from(tabs));
    let above = room.saturating_sub(listed);
    // (what is no trouble is short, and not worth the keys of the list)
    pane.why_end = match pane.why() {
        Some(_) if above > 0 => told.len().saturating_sub(above),
        _ => 0,
    };
    pane.why_top = pane.why_top.min(pane.why_end);
    let mut lines: Vec<Line> = told
        .iter()
        .skip(pane.why_top)
        .take(above)
        .map(|(bad, l)| {
            let colour = if *bad { theme.error } else { theme.symlink };
            Line::styled(fit_width(&format!(" {l}"), w), base.fg(colour))
        })
        .collect();
    if pane.here().data.is_none() && pane.why().is_none() {
        let text = t("읽는 중…", "Loading…");
        lines.push(Line::styled(fit_width(&format!(" {text}"), w), base));
    }
    let body = room.saturating_sub(lines.len());
    pane.page = body.max(1);
    let old = pane.why().is_some();
    let page = pane.here_mut();
    if page.cursor < page.top {
        page.top = page.cursor;
    } else if body > 0 && page.cursor >= page.top + body {
        page.top = page.cursor + 1 - body;
    }
    // the heading above the first item stays in view
    if page.cursor < body {
        page.top = 0;
    }
    let page = pane.here();
    // (the arrows turn a long reason first: then no row is so many away)
    if pane.why_end == 0 {
        let list = spots::rows(inner, usize::from(tabs) + lines.len(), body);
        spots::note_stops(list, page.top, page.cursor, page.rows.len(), |i| {
            page.stops_at(i)
        });
    }
    for i in page.top..(page.top + body).min(page.rows.len()) {
        let row = &page.rows[i];
        let tone = |n: usize| page.data.as_ref().map_or(Tone::Plain, |d| d.tone(n));
        let style = match row {
            Row::Item(_) | Row::Head(..) if i == page.cursor && page.stops_at(i) => {
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
            }
            // from before the read that failed
            _ if old => base.fg(theme.hidden),
            Row::Head(..) => base.add_modifier(Modifier::BOLD),
            Row::Note(_) => base.fg(theme.symlink),
            Row::Item(n) => match tone(*n) {
                Tone::Bad => base.fg(theme.error),
                Tone::Good => base.fg(theme.exec),
                Tone::Plain => base,
                Tone::Dim => base.fg(theme.hidden),
            },
        };
        lines.push(Line::styled(pane.row_line(row, w), style));
    }
    lines.truncate(room);
    lines.resize(room, Line::styled(" ".repeat(w), base));
    if tabs {
        let text = fit_width(&pane.tab_line(w), w);
        lines.insert(0, Line::styled(text, base.add_modifier(Modifier::BOLD)));
    }
    if rule {
        lines.push(Line::styled("─".repeat(w), base));
    }
    if detail {
        let detail = pane.detail(w.saturating_sub(1));
        lines.push(Line::styled(fit_width(&format!(" {detail}"), w), base));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let foot = if pane.typing {
        let keys = t("Enter 끝 · Esc 지움", "Enter done · Esc clear");
        let room = w.saturating_sub(keys.width() + 6);
        let typed = tail_width(&sanitize(&pane.here().filter), room);
        format!("/{typed}{CARET}  {keys}")
    } else {
        hint.to_string()
    };
    lines.push(Line::styled(fit_width(&format!(" {foot}"), w), bar));
    lines.truncate(inner.height.into());
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};

    fn read(pane: &mut GitPane) {
        while pane.loading() {
            pane.tick();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// A worker that died tells of what it read, not of the repository.
    #[test]
    fn a_worker_that_died_spoils_its_own_list_only() {
        let Some(tmp) = repo() else { return };
        write(tmp.path(), "a", "1\n");
        commit_all(tmp.path(), "one");
        let mut pane = GitPane::open(Arc::new(reader()), tmp.path().into(), None);
        read(&mut pane);
        pane.choose(1);
        // its end of the channel is gone
        pane.job.as_mut().unwrap().rx = mpsc::channel().1;
        pane.tick();
        assert!(matches!(pane.why(), Some(Trouble::Failed(_))));
        pane.choose(0);
        assert!(pane.why().is_none());
        // and it is tried again
        pane.choose(1);
        read(&mut pane);
        assert!(pane.why().is_none() && pane.rows_for_test() == 1);
        // a status that died is the changes' own
        pane.reload();
        pane.job.as_mut().unwrap().rx = mpsc::channel().1;
        pane.tick();
        pane.choose(2);
        read(&mut pane);
        assert!(pane.why().is_none() && pane.rows_for_test() == 1);
    }

    /// The menu decides over the changes as they are, the key copies them:
    /// the two agree on a long list, on headings and on lines.
    #[test]
    fn why_not_agrees_with_the_key_on_a_long_list_of_changes() {
        use git::{Change, Item, MODE_SUBMODULE, Section, Side};
        let Some(tmp) = repo() else { return };
        write(tmp.path(), "a", "1\n");
        commit_all(tmp.path(), "one");
        write(tmp.path(), "a", "2\n");
        let mut pane = GitPane::open(Arc::new(reader()), tmp.path().into(), None);
        read(&mut pane);
        let km = Keymap::preset("mdir").unwrap();
        let item = |i: usize, section, mode| Item {
            section,
            change: Change {
                path: format!("{i} 한 글 '\"").into(),
                letter: 'M',
                old: Side::File { mode },
                new: Side::File { mode },
            },
            folder: false,
        };
        let parts = [
            Section::Conflict,
            Section::Staged,
            Section::Changed,
            Section::Untracked,
        ];
        // all fine; some submodules among them; submodules only
        for every in [0, 3, 1] {
            let items = (0..10_000).map(|i| {
                let sub = every != 0 && i % every == 0;
                let mode = if sub { MODE_SUBMODULE } else { 0o100_644 };
                item(i, parts[i / 2_500], mode)
            });
            let Some(Data::Changes { status, .. }) = &mut pane.tabs[0][0].data else {
                panic!("the changes");
            };
            status.items = items.collect();
            pane.tabs[0][0].build(None);
            let rows = pane.tabs[0][0].rows.len();
            let at: Vec<usize> = (0..rows)
                .filter(|&i| matches!(pane.tabs[0][0].rows[i], Row::Head(..)))
                .flat_map(|head| [head, head + 1, head + 3])
                .collect();
            assert_eq!(at.len(), 12);
            for (cursor, git_runs) in at.iter().flat_map(|&c| [(c, false), (c, true)]) {
                pane.tabs[0][0].cursor = cursor;
                for (cmd, code) in [
                    (Cmd::Key(7), KeyCode::F(7)),
                    (Cmd::Letter('t'), KeyCode::Char('t')),
                    (Cmd::Letter('d'), KeyCode::Char('d')),
                ] {
                    let why = pane.why_not(cmd, git_runs);
                    let out = pane.key(KeyEvent::from(code), &km);
                    let said = match out {
                        Outcome::Notice(why) => Some(sanitize(&why)),
                        Outcome::Write(_) if git_runs => Some(before_runs().into()),
                        _ => None,
                    };
                    assert_eq!(why, said, "{every} {cursor} {code:?} {git_runs}");
                }
            }
        }
    }

    /// A held key on a dead disk does not pile up workers that never end.
    #[test]
    fn only_so_many_workers_wait_for_a_dead_disk() {
        let Some(tmp) = repo() else { return };
        let mut pane = GitPane::open(Arc::new(reader()), tmp.path().into(), None);
        read(&mut pane);
        let stuck: Vec<_> = (0..LOOKS)
            .map(|_| {
                let go = pane.look_for_test(Outcome::None);
                assert!(pane.drop_late());
                go
            })
            .collect();
        let out = pane.look(|| Outcome::None);
        assert!(matches!(out, Outcome::Notice(_)) && !pane.loading());
        // the disk answers: they end, and one may look again
        drop(stuck);
        while Arc::strong_count(&pane.looking) > 1 {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(matches!(pane.look(|| Outcome::None), Outcome::None));
    }
}
