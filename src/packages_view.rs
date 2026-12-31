//! The packages window (HDIR-340, `docs/packages.md`): the installed packages
//! [`crate::packages_run::fetch`] reads, the filter, the sort, the selection,
//! the details of one, and the drawing. The package manager is read on a
//! worker thread, when the window opens, on `r`, on `m` and after a change;
//! never by itself (npm's newer versions too, once that was agreed to). A change (`u`, `U`, `d`, `R`, `I`) is only worked out
//! here ([`crate::packages_ask`]): the app asks, and runs it on the terminal.
//! A search (`i`) is a worker's too; its results take the place of the list,
//! which is put aside until Esc. An audit (`A`) shows its rows the same way.

use crate::spots;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtOrd};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::compare_view::sanitize;
use crate::i18n::t;
use crate::keymap::{Action, Context, Keymap};
use crate::leader::Cmd;
use crate::packages::{Kind, Listing, Manager, NpmSetup, Package, PackagesError};
use crate::packages_ask::{Ask, Verb, work_out};
use crate::packages_audit::Audit;
use crate::packages_change::Change;
use crate::packages_npm::{is_public, offline_why, questions};
use crate::packages_py::old_pipx_offline;
use crate::packages_run::{Runner, audit, check_npm, fetch, npm_registries, pipx_is_old, search};
use crate::packages_search::{Results, search_args};
use crate::theme::Theme;
use crate::ui::fit_width;

/// What the rows are ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    /// Those with a newer version first, by name inside each group.
    Update,
    Name,
    Kind,
}

/// What a key asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    None,
    Close,
    /// A message for the status line.
    Notice(String),
    /// Put this on the clipboard.
    Copy(String),
}

enum Message {
    Managers(Vec<Manager>),
    /// With it the registries of npm that a yes is kept for.
    Listing(Result<Listing, PackagesError>, BTreeSet<String>),
}

/// What a yes is waited for.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Sends {
    /// brew's audit: names and versions to OSV.dev.
    Vulns,
    /// npm's newer versions: names to these registries (hosts).
    Newer(BTreeSet<String>),
}

/// One reading on a worker. Dropped (the window closed, another manager
/// asked) it is cancelled, and nothing it still sends is seen.
struct Reading {
    rx: Receiver<Message>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.cancel.store(true, AtOrd::SeqCst);
    }
}

fn read_all(
    runner: &dyn Runner,
    manager: Option<Manager>,
    offline: bool,
    cancel: &AtomicBool,
    tx: &Sender<Message>,
) -> Result<Listing, PackagesError> {
    let manager = match manager {
        Some(m) => m,
        None => {
            let mut found = runner.managers(cancel)?;
            // winget has nothing but a source on the internet, which it asks
            // even for what is installed
            if offline && found.contains(&Manager::Winget) {
                found.retain(|&m| m != Manager::Winget);
                if found.is_empty() {
                    return Err(PackagesError::Other(winget_offline()));
                }
            }
            let first = found.first().copied().ok_or(PackagesError::Missing)?;
            let _ = tx.send(Message::Managers(found));
            first
        }
    };
    if offline && manager == Manager::Pipx && pipx_is_old(runner, cancel)? {
        return Err(PackagesError::Other(old_pipx_offline()));
    }
    fetch(runner, manager, cancel)
}

/// A change being worked out on a worker. Dropped it is cancelled.
struct Working {
    rx: Receiver<Result<Ask, Vec<String>>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Working {
    fn drop(&mut self) {
        self.cancel.store(true, AtOrd::SeqCst);
    }
}

/// What a worker looked for.
enum Looked {
    Search(Result<Results, PackagesError>),
    Audit(Result<Audit, PackagesError>),
    /// npm's list with the newer versions.
    Newer(Listing),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    Search,
    Audit,
    Newer,
}

/// A search or an audit on a worker. Dropped it is cancelled.
struct Searching {
    rx: Receiver<Looked>,
    cancel: Arc<AtomicBool>,
    text: String,
    what: Look,
    /// It asks a server on the internet that is not the person's own.
    public: bool,
}

impl Drop for Searching {
    fn drop(&mut self) {
        self.cancel.store(true, AtOrd::SeqCst);
    }
}

/// What is known about the results on screen, and the list of the installed
/// put aside for them: its keys cannot reach what is not there.
struct Searched {
    /// The rows are an audit's: how many it looked at, and whether that was
    /// all.
    audit: Option<(Option<usize>, bool)>,
    text: String,
    /// The manager could look for the text.
    asked: bool,
    total: usize,
    notes: Vec<String>,
    error: Option<String>,
    /// What the search found to be installed.
    there: HashSet<Id>,
    /// What it found installed only for another architecture, and which.
    others: HashMap<Id, String>,
    /// What is installed could not be read, or not all of it.
    unknown: bool,
    rows: Vec<Package>,
    selected: HashSet<Id>,
    filter: String,
    cursor: usize,
    top: usize,
    details: bool,
}

/// Whether a found package is installed, as the search saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum There<'a> {
    Yes,
    No,
    Unknown,
    /// Not itself, but for this other architecture (apt).
    Other(&'a str),
}

impl Searched {
    fn there(&self, p: &Package) -> There<'_> {
        let id = id_of(p);
        if self.there.contains(&id) {
            There::Yes
        } else if let Some(arch) = self.others.get(&id) {
            There::Other(arch)
        } else if self.unknown {
            There::Unknown
        } else {
            There::No
        }
    }
}

/// Which package: the manager's own name for it, and what it is.
type Id = (Kind, String);

fn id_of(p: &Package) -> Id {
    (p.kind, p.id.clone())
}

pub struct PackagesPane {
    /// Tells this window from another one.
    serial: u64,
    /// The leader menu's way to updating hdir, for a question that leaves
    /// hdir out; the app keeps it current.
    pub update_way: Option<String>,
    working: Option<Working>,
    /// Worked out and waiting for the app to ask it.
    ready: Option<Ask>,
    /// What the last change (or the refusal of one) said.
    said: Vec<String>,
    /// The commands of the last change all succeeded: said as no warning.
    done: Option<String>,
    /// `said` and `done` are what came of the last run.
    ran: bool,
    runner: Arc<dyn Runner>,
    /// A clone goes with each worker until it has ended.
    readers: Arc<()>,
    /// The server this is about, asked once (`None`: this computer).
    host: Option<String>,
    /// `Some` while a worker reads.
    reading: Option<Reading>,
    managers: Vec<Manager>,
    manager: Option<Manager>,
    rows: Vec<Package>,
    notes: Vec<String>,
    /// The newer versions were all read; without it nothing marked newer is
    /// not "up to date".
    checked: bool,
    held_back: bool,
    pins_unread: bool,
    error: Option<String>,
    /// Indexes into `rows` that pass the filter, in the order shown.
    order: Vec<usize>,
    cursor: usize,
    top: usize,
    /// Rows the last drawing showed (what PageUp / PageDown move by).
    page: usize,
    filter: String,
    /// A yes is waited for before names are sent. That for OSV.dev: given now
    /// or once (a worker looks), and the file that keeps it; npm's are in
    /// files beside that.
    to_send: Option<Sends>,
    /// All of that question was on the screen: without that `y` is no yes.
    send_seen: bool,
    /// Nothing may be sent to the internet (`offline_mode`).
    offline: bool,
    /// What the file said when the list was last read.
    kept: Arc<AtomicBool>,
    /// A yes given in this window.
    given: bool,
    consent: Option<PathBuf>,
    /// npm's folder and registries, and the hosts a yes was given for: here
    /// or, on this computer or server, before.
    npm: Option<NpmSetup>,
    agreed: BTreeSet<String>,
    /// Those of a yes in this window.
    given_to: BTreeSet<String>,
    /// What only came with another package is listed too (`a`).
    all: bool,
    /// Keys go into the filter.
    typing: bool,
    sort: SortKey,
    reverse: bool,
    selected: HashSet<Id>,
    /// The package under the cursor is shown in full in the lower part.
    details: bool,
    /// The text to search for, being typed.
    prompt: Option<String>,
    searching: Option<Searching>,
    /// `Some` while `rows` are the results of a search.
    searched: Option<Searched>,
    /// The text searched for last, to edit.
    last: String,
    /// What the install being asked about names.
    installing: Vec<Id>,
    /// Where the cursor goes when the next list is there: the first of these
    /// that is in it.
    goto: Vec<Id>,
    /// Full screen asked for (a narrow window shows it full anyway).
    pub full: bool,
}

impl PackagesPane {
    pub fn open(runner: Arc<dyn Runner>) -> Self {
        Self::open_counted(runner, &Arc::default())
    }

    /// As [`open`](Self::open), `readers` counting the workers still alive:
    /// its count beyond one. Quitting waits for them.
    pub fn open_counted(runner: Arc<dyn Runner>, readers: &Arc<()>) -> Self {
        Self::open_keeping(runner, readers, None)
    }

    /// As [`open_counted`](Self::open_counted), a yes to sending names to
    /// OSV.dev kept in the file `consent`.
    pub fn open_keeping(
        runner: Arc<dyn Runner>,
        readers: &Arc<()>,
        consent: Option<PathBuf>,
    ) -> Self {
        Self::open_set(runner, readers, consent, false)
    }

    /// As [`open_keeping`](Self::open_keeping), the `offline_mode` known
    /// before anything is asked.
    pub fn open_set(
        runner: Arc<dyn Runner>,
        readers: &Arc<()>,
        consent: Option<PathBuf>,
        offline: bool,
    ) -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let mut pane = Self {
            serial: SERIAL.fetch_add(1, AtOrd::Relaxed),
            update_way: None,
            working: None,
            ready: None,
            said: Vec::new(),
            done: None,
            ran: false,
            readers: Arc::clone(readers),
            host: runner.host(),
            runner,
            reading: None,
            managers: Vec::new(),
            manager: None,
            rows: Vec::new(),
            notes: Vec::new(),
            checked: false,
            held_back: false,
            pins_unread: false,
            error: None,
            order: Vec::new(),
            cursor: 0,
            top: 0,
            page: 10,
            filter: String::new(),
            to_send: None,
            send_seen: false,
            offline,
            kept: Arc::default(),
            given: false,
            consent,
            npm: None,
            agreed: BTreeSet::new(),
            given_to: BTreeSet::new(),
            all: false,
            typing: false,
            sort: SortKey::Update,
            reverse: false,
            selected: HashSet::new(),
            details: false,
            prompt: None,
            searching: None,
            searched: None,
            last: String::new(),
            installing: Vec::new(),
            goto: Vec::new(),
            full: false,
        };
        pane.start();
        pane
    }

    /// Read on a new worker; an earlier one is cancelled.
    fn start(&mut self) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (runner, stop) = (Arc::clone(&self.runner), Arc::clone(&cancel));
        let (manager, offline) = (self.manager, self.offline);
        let alive = Arc::clone(&self.readers);
        let (file, kept) = (self.consent.clone(), Arc::clone(&self.kept));
        self.error = None;
        let started = std::thread::Builder::new()
            .name("hdir-packages".into())
            .spawn(move || {
                // until the command has been stopped or has ended
                let _alive = alive;
                let there = file.as_deref().is_some_and(Path::is_file);
                kept.store(there, AtOrd::SeqCst);
                let result = read_all(&*runner, manager, offline, &stop, &tx);
                let setup = result.as_ref().ok().and_then(|l| l.npm.as_ref());
                let mut agreed = BTreeSet::new();
                if let (Some(file), Some(setup)) = (file, setup) {
                    let host = runner.host();
                    agreed = setup.registries.hosts();
                    agreed.retain(|to| npm_consent(&file, host.as_deref(), to).is_file());
                }
                let _ = tx.send(Message::Listing(result, agreed));
            });
        match started {
            Ok(_) => self.reading = Some(Reading { rx, cancel }),
            Err(e) => {
                self.reading = None;
                self.error = Some(e.to_string());
            }
        }
    }

    /// Take what the worker sent; true when something visible changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        while let Some(reading) = &self.reading {
            match reading.rx.try_recv() {
                Ok(Message::Managers(found)) => {
                    self.manager = found.first().copied();
                    self.managers = found;
                }
                Ok(Message::Listing(result, agreed)) => {
                    self.reading = None;
                    // (one taken back on the disk is asked again)
                    self.agreed = agreed;
                    self.agreed.extend(self.given_to.iter().cloned());
                    let read = result.is_ok();
                    self.apply(result);
                    if read {
                        self.newer_by_itself();
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.reading = None;
                    let why = t("수집이 중단됨", "collection was interrupted");
                    self.apply(Err(PackagesError::Other(why.into())));
                }
            }
            changed = true;
        }
        changed |= self.tick_search();
        changed | self.tick_working()
    }

    fn tick_search(&mut self) -> bool {
        let Some(searching) = &self.searching else {
            return false;
        };
        let looked = match searching.rx.try_recv() {
            Ok(looked) => looked,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                let why = t("검색이 중단됨", "the search was interrupted");
                let why = Err(PackagesError::Other(why.into()));
                match searching.what {
                    Look::Audit => Looked::Audit(why.map(|()| Audit::default())),
                    Look::Search => Looked::Search(why.map(|()| Results::default())),
                    Look::Newer => {
                        self.searching = None;
                        self.said = vec![t("확인이 중단됨", "the check was interrupted").into()];
                        return true;
                    }
                }
            }
        };
        let text = searching.text.clone();
        self.searching = None;
        match looked {
            Looked::Search(result) => self.show_results(text, result),
            Looked::Audit(result) => self.show_audit(result),
            Looked::Newer(listing) => self.apply(Ok(listing)),
        }
        true
    }

    /// Search for `text` on a new worker; an earlier one is cancelled.
    fn search(&mut self, text: String) {
        let Some(manager) = self.manager else {
            return;
        };
        // a question about rows that are going
        self.working = None;
        self.ready = None;
        self.hush();
        self.last = text.clone();
        let asked = text.clone();
        let setup = self.npm.as_ref().filter(|_| manager == Manager::Npm);
        let public = manager == Manager::Npm
            && setup
                .and_then(|s| s.registries.common.as_deref())
                .is_none_or(is_public);
        if self.offline && public {
            self.said = vec![offline_why()];
            return;
        }
        let offline = self.offline;
        // (an old pipx may fetch a pip)
        let public = public || manager == Manager::Pipx;
        self.look(text, Look::Search, public, move |runner, stop| {
            // it can be another one by now
            if offline
                && manager == Manager::Npm
                && (npm_registries(runner, &[], stop).common.as_deref()).is_none_or(is_public)
            {
                return Looked::Search(Err(PackagesError::Other(offline_why())));
            }
            // (it looks at what is installed)
            if offline && manager == Manager::Pipx {
                match pipx_is_old(runner, stop) {
                    Ok(false) => {}
                    Ok(true) => {
                        return Looked::Search(Err(PackagesError::Other(old_pipx_offline())));
                    }
                    Err(e) => return Looked::Search(Err(e)),
                }
            }
            Looked::Search(search(runner, manager, &asked, stop))
        });
    }

    fn why_no_audit(&self) -> Option<String> {
        let Some(manager) = self.manager else {
            return Some(self.no_rows());
        };
        if let Some(why) = self.why_search_runs() {
            return Some(why);
        }
        if self.reading.is_some() {
            return Some(still_reading());
        }
        (manager == Manager::Brew && self.offline).then(audit_offline)
    }

    /// Ask what is wrong with what is installed (`A`), on a worker.
    fn start_audit(&mut self) {
        let Some(manager) = self.manager else {
            return self.refuse(self.no_rows());
        };
        if self.wait_for_search() {
            return;
        }
        self.working = None;
        self.ready = None;
        self.hush();
        if let Some(why) = self.why_no_audit() {
            self.said = vec![why];
            return;
        }
        let sends = manager == Manager::Brew;
        if sends && !self.given && !self.kept.load(AtOrd::SeqCst) {
            self.ask_to_send(Sends::Vulns);
            return;
        }
        // written only for a yes given here: one taken back stays so
        let keep = self.consent.clone().filter(|_| sends && self.given);
        self.look(String::new(), Look::Audit, sends, move |runner, stop| {
            if let Some(file) = keep {
                remember(&file);
            }
            Looked::Audit(audit(runner, manager, stop))
        });
    }

    fn look(
        &mut self,
        text: String,
        what: Look,
        public: bool,
        job: impl FnOnce(&dyn Runner, &AtomicBool) -> Looked + Send + 'static,
    ) {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (runner, stop) = (Arc::clone(&self.runner), Arc::clone(&cancel));
        let alive = Arc::clone(&self.readers);
        let started = std::thread::Builder::new()
            .name("hdir-packages".into())
            .spawn(move || {
                let _alive = alive;
                let _ = tx.send(job(&*runner, &stop));
            });
        match started {
            Ok(_) => {
                self.searching = Some(Searching {
                    rx,
                    cancel,
                    text,
                    what,
                    public,
                });
            }
            Err(e) => self.said = vec![e.to_string()],
        }
    }

    /// npm's packages by the registry that would be told of them, without
    /// those the offline mode keeps from it.
    fn npm_hosts(&self) -> BTreeSet<String> {
        let Some(setup) = &self.npm else {
            return BTreeSet::new();
        };
        let rows = self.searched.as_ref().map_or(&self.rows, |s| &s.rows);
        let mut hosts: BTreeSet<String> = questions(rows, &setup.registries)
            .hosts
            .into_keys()
            .collect();
        hosts.retain(|h| !(self.offline && is_public(h)));
        hosts
    }

    fn why_no_newer_check(&self) -> Option<String> {
        if let Some(why) = self.why_search_runs().or_else(|| self.why_not_in_results()) {
            return Some(why);
        }
        if self.reading.is_some() {
            return Some(still_reading());
        }
        if self.npm_hosts().is_empty() {
            let public = self.offline.then(offline_why);
            return Some(public.unwrap_or_else(|| {
                t(
                    "새 버전을 물을 저장소가 없거나 알 수 없음",
                    "There is no known registry to ask for newer versions",
                )
                .into()
            }));
        }
        None
    }

    /// Look for newer versions of npm's packages (`R`: it has no index to
    /// refresh). That tells their registries what is installed: asked once.
    /// [`Self::why_no_newer_check`] has been asked.
    fn check_newer(&mut self) {
        self.hush();
        let hosts = self.npm_hosts();
        let new: BTreeSet<String> = hosts.difference(&self.agreed).cloned().collect();
        if new.is_empty() {
            self.ask_newer(BTreeSet::new());
        } else {
            self.ask_to_send(Sends::Newer(new));
        }
    }

    /// The list was read: what was agreed to is asked without a question.
    fn newer_by_itself(&mut self) {
        let free = self.searching.is_none() && self.searched.is_none();
        if free && !self.npm_hosts().is_disjoint(&self.agreed) {
            self.ask_newer(BTreeSet::new());
        }
    }

    /// Ask the registries that are agreed to; the yes for `new` is kept.
    fn ask_newer(&mut self, new: BTreeSet<String>) {
        let Some(setup) = self.npm.clone() else {
            return;
        };
        self.working = None;
        self.ready = None;
        let mut hosts = self.npm_hosts();
        hosts.retain(|h| self.agreed.contains(h));
        let public = hosts.iter().any(|h| is_public(h));
        let rows = self.rows.clone();
        let (file, computer) = (self.consent.clone(), self.host.clone());
        self.look(String::new(), Look::Newer, public, move |runner, stop| {
            for host in &new {
                if let Some(file) = &file {
                    remember(&npm_consent(file, computer.as_deref(), host));
                }
            }
            Looked::Newer(check_npm(runner, rows, &setup, &hosts, stop))
        });
    }

    /// Put the answer of a search where the list is.
    fn show_results(&mut self, text: String, result: Result<Results, PackagesError>) {
        let Some(manager) = self.manager else {
            return;
        };
        self.working = None;
        self.ready = None;
        let (results, error) = match result {
            Ok(results) => (results, None),
            Err(e) => (Results::default(), Some(e.message())),
        };
        let mut aside = self.set_aside();
        aside.audit = None;
        aside.there = results
            .found
            .iter()
            .filter(|f| f.installed)
            .map(|f| (f.kind, f.id.clone()))
            .collect();
        aside.others = (results.found.iter())
            .filter_map(|f| Some(((f.kind, f.id.clone()), f.other_arch.clone()?)))
            .collect();
        // only what to write for an installed one
        let versions: HashMap<Id, &str> = aside
            .rows
            .iter()
            .map(|p| (id_of(p), p.installed.as_str()))
            .collect();
        self.rows = results
            .found
            .into_iter()
            .map(|f| {
                let version = versions.get(&(f.kind, f.id.clone()));
                let installed = version.map_or_else(String::new, |v| (*v).to_string());
                Package {
                    name: f.name,
                    id: f.id,
                    kind: f.kind,
                    installed,
                    available: None,
                    description: f.description,
                    pinned: false,
                    usable: f.usable,
                    versions_of_id: 1,
                    requested: true,
                }
            })
            .collect();
        drop(versions);
        aside.asked = !search_args(manager, &text).is_empty();
        aside.text = text;
        aside.total = results.total;
        aside.notes = results.notes;
        aside.unknown = results.installed_unknown;
        aside.error = error;
        self.put_up(aside);
    }

    /// The list of the installed, to put aside for other rows; or what was
    /// put aside already.
    fn set_aside(&mut self) -> Searched {
        match self.searched.take() {
            Some(before) => before,
            None => Searched {
                audit: None,
                text: String::new(),
                asked: false,
                total: 0,
                notes: Vec::new(),
                error: None,
                there: HashSet::new(),
                others: HashMap::new(),
                unknown: false,
                rows: std::mem::take(&mut self.rows),
                selected: std::mem::take(&mut self.selected),
                filter: std::mem::take(&mut self.filter),
                cursor: self.cursor,
                top: self.top,
                details: self.details,
            },
        }
    }

    /// Show the rows now in place, from the top.
    fn put_up(&mut self, aside: Searched) {
        self.searched = Some(aside);
        self.selected.clear();
        self.filter.clear();
        self.typing = false;
        self.details = false;
        self.cursor = 0;
        self.top = 0;
        self.rebuild(None);
    }

    fn show_audit(&mut self, result: Result<Audit, PackagesError>) {
        self.working = None;
        self.ready = None;
        let (audit, error) = match result {
            Ok(audit) => (audit, None),
            Err(e) => (Audit::default(), Some(e.message())),
        };
        let mut aside = self.set_aside();
        aside.audit = Some((audit.checked, audit.complete));
        aside.there = audit.rows.iter().map(id_of).collect();
        aside.others = HashMap::new();
        aside.unknown = false;
        aside.asked = true;
        aside.text = String::new();
        aside.total = audit.rows.len();
        aside.notes = audit.notes;
        aside.error = error;
        self.rows = audit.rows;
        self.put_up(aside);
    }

    /// The `offline_mode` setting, as it is now. Turned on, it takes back a
    /// question about sending, ends what asks a public server, and leaves
    /// winget for another manager, if there is one.
    pub fn set_offline(&mut self, on: bool) {
        let turned_on = on && !self.offline;
        self.offline = on;
        if !turned_on {
            return;
        }
        self.to_send = None;
        // (dropping them stops the program)
        if let Some(asks) = self.searching.take_if(|s| s.public) {
            self.said = vec![match asks.what {
                Look::Audit => audit_offline(),
                Look::Search if self.manager == Some(Manager::Pipx) => stopped_search(),
                Look::Search | Look::Newer => offline_why(),
            }];
        }
        // before they were asked it may still be winget
        if self.manager.is_none_or(|m| m == Manager::Winget) {
            self.managers.clear();
            self.manager = None;
            self.prompt = None;
            self.searching = None;
            self.searched = None;
            self.filter.clear();
            self.typing = false;
            self.reset();
        } else if self
            .manager
            .is_some_and(|m| m == Manager::Npm || m.py().is_some())
        {
            // a change that was worked out may fetch from a public registry
            self.forget_ask();
            // and an old pipx only to list
            if self.manager == Some(Manager::Pipx) && self.reading.is_some() {
                self.start();
            }
        }
        self.managers.retain(|&m| m != Manager::Winget);
    }

    fn ask_to_send(&mut self, what: Sends) {
        self.to_send = Some(what);
        // until it is drawn
        self.send_seen = false;
    }

    /// Waiting for a yes before names are sent.
    pub fn asks_to_send(&self) -> bool {
        self.to_send.is_some()
    }

    /// The question about sending is answered no.
    pub fn refuse_send(&mut self) {
        self.to_send = None;
    }

    /// The rows are an audit's.
    pub fn in_audit(&self) -> bool {
        self.searched.as_ref().is_some_and(|s| s.audit.is_some())
    }

    /// Back to the list of the installed, as it was left.
    fn leave_results(&mut self) {
        self.searching = None;
        let Some(aside) = self.searched.take() else {
            return;
        };
        self.rows = aside.rows;
        self.selected = aside.selected;
        self.filter = aside.filter;
        self.cursor = aside.cursor;
        self.top = aside.top;
        self.details = aside.details;
        self.typing = false;
        self.hush();
        self.rebuild(None);
    }

    /// The search is being typed.
    pub fn search_line(&self) -> bool {
        self.prompt.is_some()
    }

    pub fn searching(&self) -> bool {
        self.searching.is_some()
    }

    fn auditing(&self) -> bool {
        (self.searching.as_ref()).is_some_and(|s| s.what == Look::Audit)
    }

    /// npm's registries are being asked for newer versions.
    pub fn looks_for_newer(&self) -> bool {
        (self.searching.as_ref()).is_some_and(|s| s.what == Look::Newer)
    }

    /// The rows are what a search found.
    pub fn in_results(&self) -> bool {
        self.searched.is_some()
    }

    fn why_not_in_results(&self) -> Option<String> {
        self.searched.as_ref()?;
        Some(
            if self.in_audit() {
                t(
                    "취약점 목록에서는 안 됨: Esc로 목록에 돌아가서",
                    "Not in the audit: Esc goes back to the list",
                )
            } else {
                t(
                    "검색 결과에서는 안 됨: Esc로 목록에 돌아가서",
                    "Not in the search results: Esc goes back to the list",
                )
            }
            .into(),
        )
    }

    /// A key of the list of the installed, pressed over the results.
    fn not_in_results(&mut self) -> bool {
        let Some(why) = self.why_not_in_results() else {
            return false;
        };
        self.done = None;
        self.said = vec![why];
        true
    }

    fn tick_working(&mut self) -> bool {
        let Some(working) = &self.working else {
            return false;
        };
        let result = match working.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Err(vec![t("확인이 중단됨", "the check was interrupted").into()])
            }
        };
        self.working = None;
        match result {
            Ok(ask) => self.ready = Some(ask),
            Err(why) => self.said = why,
        }
        true
    }

    /// The packages `verb` is about, and those left out of it because there
    /// is nothing to do to them.
    fn targets(&self, verb: Verb) -> (Vec<Package>, Vec<String>) {
        let left_out = self.nothing_to_do(verb);
        let (mut chosen, mut left) = (Vec::new(), Vec::new());
        for p in self.picked() {
            if !left_out(p) {
                chosen.push(p.clone());
            } else if verb != Verb::Upgrade || !left.contains(&p.id) {
                left.push(p.id.clone());
            }
        }
        (chosen, left)
    }

    /// Whether there is nothing for `verb` to do to a package: it is known
    /// that there is no newer version, or it is installed already. A newer
    /// version of one installed version of an id is that id's.
    fn nothing_to_do(&self, verb: Verb) -> impl Fn(&Package) -> bool + '_ {
        let newer: Option<HashSet<Id>> = (verb == Verb::Upgrade && self.checked && !self.held_back)
            .then(|| {
                let newer = self.rows.iter().filter(|p| p.available.is_some());
                newer.map(id_of).collect()
            });
        let found = self.searched.as_ref().filter(|_| verb == Verb::Install);
        move |p| {
            newer.as_ref().is_some_and(|ids| !ids.contains(&id_of(p)))
                || found.is_some_and(|f| f.there(p) == There::Yes)
        }
    }

    /// Why `verb` cannot be worked out now.
    fn why_no_request(&self, verb: Verb) -> Option<String> {
        if self.working.is_some() || self.ready.is_some() {
            return Some(
                t(
                    "앞의 확인이 아직 끝나지 않음",
                    "Still working out the one before",
                )
                .into(),
            );
        }
        let Some(manager) = self.manager else {
            return Some(self.no_rows());
        };
        if manager == Manager::Npm && verb == Verb::Refresh {
            return self.why_no_newer_check();
        }
        if manager.py().is_some() && matches!(verb, Verb::Refresh | Verb::UpgradeAll) {
            let name = manager.name();
            return self.why_not_in_results().or_else(|| {
                Some(crate::tr!(
                    "{name}의 새 버전은 확인하지 않음: 고른 뒤 u로 업그레이드",
                    "Newer versions are not checked for {name}: select packages, then u"
                ))
            });
        }
        if verb != Verb::Install
            && let Some(why) = self.why_not_in_results()
        {
            return Some(why);
        }
        if let Some(why) = self.why_search_runs() {
            return Some(why);
        }
        if verb == Verb::Install && (self.searched.is_none() || self.in_audit()) {
            let how = t(
                "설치는 i로 검색한 결과에서 I",
                "To install, search with i, then press I",
            );
            return Some(how.into());
        }
        // the rows may be those of before, and a reading dnf may hold the lock
        if self.reading.is_some() {
            return Some(still_reading());
        }
        if matches!(verb, Verb::Upgrade | Verb::Install | Verb::Remove) {
            let left_out = self.nothing_to_do(verb);
            // (copied only for the reason: this is asked at every draw)
            if self.picked().all(left_out) {
                let (_, left) = self.targets(verb);
                let names = sanitize(&left.join(" "));
                return Some(match (left.is_empty(), verb) {
                    (true, _) => self.no_rows(),
                    (false, Verb::Upgrade) => {
                        crate::tr!("새 버전이 없음: {names}", "No newer version: {names}")
                    }
                    (false, _) => {
                        crate::tr!("이미 설치되어 있음: {names}", "Already installed: {names}")
                    }
                });
            }
        }
        let nothing_newer = !self.rows.iter().any(|p| p.available.is_some());
        if manager == Manager::Npm && verb == Verb::UpgradeAll && !self.checked && nothing_newer {
            let how = t(
                "새 버전을 아직 모름: R로 먼저 확인",
                "Newer versions are not known yet: check with R first",
            );
            return Some(how.into());
        }
        None
    }

    /// Say why a key did nothing, in the place of what was said before. What
    /// the last run said is not given up for there being no row.
    fn refuse(&mut self, why: String) {
        if self.ran && why == self.no_rows() {
            return;
        }
        self.hush();
        self.said = vec![why];
    }

    /// Work out a change of the selected packages (or the one under the
    /// cursor), of all, or of the index, on a worker.
    fn request(&mut self, verb: Verb) {
        if let Some(why) = self.why_no_request(verb) {
            return self.refuse(why);
        }
        let Some(manager) = self.manager else {
            return;
        };
        if manager == Manager::Npm && verb == Verb::Refresh {
            return self.check_newer();
        }
        self.hush();
        let (upgraded, current) = self.targets(verb);
        if verb == Verb::Install {
            self.installing = upgraded.iter().map(id_of).collect();
        }
        let change = match verb {
            Verb::Upgrade => Change::Upgrade(upgraded),
            Verb::Install => Change::Install(upgraded),
            Verb::Remove => Change::Remove(self.chosen()),
            Verb::Refresh => Change::Refresh,
            Verb::UpgradeAll => Change::UpgradeAll(Listing {
                packages: self.rows.clone(),
                notes: self.notes.clone(),
                checked: self.checked,
                held_back: self.held_back,
                pins_unread: self.pins_unread,
                npm: self.npm.clone(),
            }),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let (runner, stop) = (Arc::clone(&self.runner), Arc::clone(&cancel));
        let alive = Arc::clone(&self.readers);
        let way = self.update_way.clone();
        let offline = self.offline;
        let started = std::thread::Builder::new()
            .name("hdir-packages".into())
            .spawn(move || {
                let _alive = alive;
                let way = way.as_deref();
                let asked = work_out(&*runner, manager, verb, &change, &stop, way, offline);
                let _ = tx.send(asked.map(|ask| Ask { current, ..ask }));
            });
        match started {
            Ok(_) => self.working = Some(Working { rx, cancel }),
            Err(e) => self.said = vec![e.to_string()],
        }
    }

    /// The selected packages, or else the one under the cursor.
    fn picked(&self) -> impl Iterator<Item = &Package> {
        let none = self.selected.is_empty();
        let cursor = self.current().filter(|_| none);
        let marked = move |p: &&Package| !none && self.selected.contains(&id_of(p));
        cursor.into_iter().chain(self.rows.iter().filter(marked))
    }

    fn chosen(&self) -> Vec<Package> {
        self.picked().cloned().collect()
    }

    /// The change waiting to be asked.
    pub fn take_ask(&mut self) -> Option<Ask> {
        self.ready.take()
    }

    pub fn has_ask(&self) -> bool {
        self.ready.is_some()
    }

    pub fn checking(&self) -> bool {
        self.working.is_some()
    }

    /// Drop the check the last key started, and the question it worked out:
    /// that key was the start of a paste.
    pub fn forget_ask(&mut self) {
        self.working = None;
        self.ready = None;
        self.installing.clear();
    }

    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// Say this in the window.
    pub fn tell(&mut self, said: Vec<String>) {
        self.ran = false;
        self.said = said;
    }

    /// What reaches the package manager.
    pub fn runner(&self) -> Arc<dyn Runner> {
        Arc::clone(&self.runner)
    }

    /// Drop what was said.
    fn hush(&mut self) {
        self.said.clear();
        self.done = None;
        self.ran = false;
    }

    /// Commands have run on the terminal: what went wrong, or that all
    /// succeeded, and the list again.
    pub fn after_run(&mut self, said: Vec<String>, done: Option<String>) {
        // an install was asked about in the results: to the list, on what is new
        if self.searched.is_some() {
            self.leave_results();
            self.goto = std::mem::take(&mut self.installing);
            if done.is_some() {
                self.filter.clear();
                self.details = false;
            }
        }
        self.prompt = None;
        self.selected.clear();
        self.said = said;
        self.done = done;
        self.ran = true;
        self.ready = None;
        self.working = None;
        self.start();
    }

    fn apply(&mut self, result: Result<Listing, PackagesError>) {
        let mut keep = self.cursor_key();
        // for this list only: not one read later
        let goto = std::mem::take(&mut self.goto);
        match result {
            Ok(listing) => {
                self.rows = listing.packages;
                self.notes = listing.notes;
                self.checked = listing.checked;
                self.held_back = listing.held_back;
                self.pins_unread = listing.pins_unread;
                self.npm = listing.npm;
                let there: HashSet<Id> = self.rows.iter().map(id_of).collect();
                self.selected.retain(|id| there.contains(id));
                if let Some(id) = goto.into_iter().find(|id| there.contains(id)) {
                    keep = Some((id, String::new()));
                }
            }
            // an old list is not shown as if it were this one; the selection
            // waits for the next list
            Err(e) => {
                self.clear_list();
                self.error = Some(e.message());
            }
        }
        self.rebuild(keep);
    }

    fn clear_list(&mut self) {
        self.rows.clear();
        self.notes.clear();
        self.checked = false;
        self.held_back = false;
        self.pins_unread = false;
        self.npm = None;
    }

    fn why_search_runs(&self) -> Option<String> {
        let why = match self.searching.as_ref()?.what {
            Look::Audit => t("검사 중 (Esc 취소)", "Checking (Esc cancels)"),
            Look::Newer => t(
                "새 버전 확인 중 (Esc 취소)",
                "Checking for newer versions (Esc cancels)",
            ),
            Look::Search => t("검색 중 (Esc 취소)", "Searching (Esc cancels)"),
        };
        Some(why.into())
    }

    /// Only Esc ends a search: its results would land on another list.
    fn wait_for_search(&mut self) -> bool {
        let Some(why) = self.why_search_runs() else {
            return false;
        };
        self.refuse(why);
        true
    }

    /// Why a command of the leader menu does nothing now.
    pub fn why_not(&self, cmd: Cmd) -> Option<String> {
        match cmd {
            Cmd::Key(8) => self.why_no_request(Verb::Remove),
            Cmd::Letter(c) => match c {
                'u' => self.why_no_request(Verb::Upgrade),
                'U' => self.why_no_request(Verb::UpgradeAll),
                'd' => self.why_no_request(Verb::Remove),
                'R' => self.why_no_request(Verb::Refresh),
                'I' => self.why_no_request(Verb::Install),
                'm' => self.why_no_next_manager(),
                'A' => self.why_no_audit(),
                'i' => self.why_no_prompt(),
                'r' => self.why_no_reload(),
                'y' => self.current().is_none().then(|| self.no_rows()),
                'a' | 's' | '>' | '<' | '=' => self.why_not_in_results(),
                _ => None,
            },
            Cmd::Action(Action::Enter) => self.why_no_details(),
            _ => None,
        }
    }

    fn why_no_reload(&self) -> Option<String> {
        self.why_search_runs().or_else(|| self.why_not_in_results())
    }

    fn why_no_next_manager(&self) -> Option<String> {
        self.why_no_reload().or_else(|| {
            (!self.several()).then(|| match self.manager {
                None => self.no_rows(),
                Some(_) => t("다른 패키지 관리자가 없음", "There is no other manager").into(),
            })
        })
    }

    fn why_no_prompt(&self) -> Option<String> {
        if self.manager.is_none() {
            return Some(self.no_rows());
        }
        self.reading.is_some().then(still_reading)
    }

    /// (Enter also takes the details away, with no row under the cursor.)
    fn why_no_details(&self) -> Option<String> {
        (!self.details && self.current().is_none()).then(|| self.no_rows())
    }

    /// What is said where there is no row.
    fn no_rows(&self) -> String {
        if let Some(found) = &self.searched {
            if let Some(e) = &found.error {
                sanitize(e)
            } else if let Some((checked, complete)) = found.audit
                && self.filter.is_empty()
            {
                audit_empty(self, checked, complete)
            } else if !found.asked {
                t("검색하지 않음", "Not searched").into()
            } else if !self.filter.is_empty() {
                t("일치하는 항목 없음", "Nothing matches").into()
            } else {
                t("찾은 패키지가 없음", "Nothing found").into()
            }
        } else if let Some(e) = &self.error {
            if self.runner.lost() {
                sanitize(e)
            } else {
                format!("{} · r {}", sanitize(e), t("다시 시도", "try again"))
            }
        } else if self.loading() {
            t("읽는 중…", "Loading…").into()
        } else if !self.filter.is_empty() {
            let needle = self.filter.to_lowercase();
            let hidden = |p: &Package| !self.lists(p) && matches(p, &needle);
            if self.rows.iter().any(hidden) {
                t(
                    "일치하는 항목 없음 · a 의존성까지 보기",
                    "Nothing matches · a shows dependencies",
                )
                .into()
            } else {
                t("일치하는 항목 없음", "Nothing matches").into()
            }
        } else {
            t("설치된 패키지가 없음", "No packages installed").into()
        }
    }

    /// Read again, unless a reading is on its way.
    fn reload(&mut self) {
        if self.wait_for_search() || self.not_in_results() {
            return;
        }
        // what waits to be asked was made from the list that goes
        self.working = None;
        self.ready = None;
        if self.reading.is_none() {
            self.hush();
            self.start();
        }
    }

    fn next_manager(&mut self) {
        if let Some(why) = self.why_no_next_manager() {
            return self.refuse(why);
        }
        let at = self.managers.iter().position(|&m| Some(m) == self.manager);
        self.manager = Some(self.managers[(at.unwrap_or(0) + 1) % self.managers.len()]);
        self.reset();
    }

    /// Read another manager's list in the place of this one.
    fn reset(&mut self) {
        self.clear_list();
        self.selected.clear();
        // a change of the other manager's packages
        self.working = None;
        self.ready = None;
        self.hush();
        self.details = false;
        self.cursor = 0;
        self.top = 0;
        self.rebuild(None);
        self.start();
    }

    pub fn loading(&self) -> bool {
        self.reading.is_some()
    }

    pub fn host(&self) -> Option<&str> {
        self.host.as_deref()
    }

    pub fn details(&self) -> bool {
        self.details
    }

    /// There is more than one manager to go through.
    pub fn several(&self) -> bool {
        self.managers.len() > 1
    }

    pub fn manager(&self) -> Option<Manager> {
        self.manager
    }

    /// Keys are text: of the filter, or of the search.
    pub fn typing(&self) -> bool {
        self.typing || self.prompt.is_some()
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Why there is no list.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn sort(&self) -> (SortKey, bool) {
        (self.sort, self.reverse)
    }

    /// How many rows are marked: the selection is by id (what a command
    /// names), and every installed version of an id is marked with it.
    pub fn selected_count(&self) -> usize {
        let marked = |p: &&Package| self.selected.contains(&id_of(p));
        self.rows.iter().filter(marked).count()
    }

    /// How many of the marked rows the filter does not show.
    pub fn hidden_selected_count(&self) -> usize {
        let marked = |p: &Package| self.selected.contains(&id_of(p));
        let shown = self.order.iter().filter(|&&i| marked(&self.rows[i]));
        self.selected_count() - shown.count()
    }

    pub fn current(&self) -> Option<&Package> {
        self.order.get(self.cursor).map(|&i| &self.rows[i])
    }

    /// The packages that pass the filter, in order.
    pub fn shown(&self) -> Vec<&Package> {
        self.order.iter().map(|&i| &self.rows[i]).collect()
    }

    /// The row under the cursor, told apart from another version of itself.
    fn cursor_key(&self) -> Option<(Id, String)> {
        self.current().map(|p| (id_of(p), p.installed.clone()))
    }

    /// Whether the list has this row: what only came with another package is
    /// left out unless asked for. A search shows all it found.
    fn lists(&self, p: &Package) -> bool {
        self.all || p.requested || self.searched.is_some()
    }

    /// How many rows are left out for having only come with another.
    fn left_out(&self) -> usize {
        self.rows.iter().filter(|p| !self.lists(p)).count()
    }

    fn toggle_all(&mut self) {
        if self.not_in_results() {
            return;
        }
        let keep = self.cursor_key();
        self.all = !self.all;
        self.rebuild(keep);
    }

    /// Order and filter the rows; the cursor stays on the package `keep`.
    fn rebuild(&mut self, keep: Option<(Id, String)>) {
        let needle = self.filter.to_lowercase();
        let mut order: Vec<usize> = (0..self.rows.len())
            .filter(|&i| self.lists(&self.rows[i]) && matches(&self.rows[i], &needle))
            .collect();
        // what a search found keeps its order
        if self.searched.is_none() {
            order.sort_by(|&a, &b| compare(&self.rows[a], &self.rows[b], self.sort));
            if self.reverse {
                order.reverse();
            }
        }
        // stable: inside each group the order stays. An exact name first,
        // then the other names, then the descriptions
        order.sort_by_key(|&i| {
            let p = &self.rows[i];
            (!exactly(p, &needle), !named(p, &needle))
        });
        self.order = order;
        let at = keep.and_then(|(id, version)| {
            let is = |i: &usize| id_of(&self.rows[*i]) == id;
            let exact = |i: &usize| is(i) && self.rows[*i].installed == version;
            let found = self.order.iter().position(exact);
            found.or_else(|| self.order.iter().position(is))
        });
        self.cursor = at
            .unwrap_or(self.cursor)
            .min(self.order.len().saturating_sub(1));
    }

    pub fn key(&mut self, key: KeyEvent, km: &Keymap) -> Outcome {
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // only `y` is a yes; any other key is a no, and does nothing else
        if let Some(what) = self.to_send.take() {
            if plain && key.code == KeyCode::Char('y') && self.send_seen {
                match what {
                    Sends::Vulns => {
                        self.given = true;
                        self.start_audit();
                    }
                    Sends::Newer(hosts) => {
                        self.agreed.extend(hosts.iter().cloned());
                        self.given_to.extend(hosts.iter().cloned());
                        self.ask_newer(hosts);
                    }
                }
            } else if matches!(what, Sends::Newer(_)) {
                // the others were agreed to before
                self.newer_by_itself();
            }
            return Outcome::None;
        }
        if self.prompt.is_some() {
            if let Some(out) = self.prompt_key(&key, plain) {
                return out;
            }
        } else if self.typing
            && let Some(out) = self.typing_key(&key, plain)
        {
            return out;
        }
        if !self.typing()
            && plain
            && let Some(out) = self.command_key(&key)
        {
            return out;
        }
        match km.lookup(Context::Panel, &key) {
            Some(action) => self.act(action),
            None => Outcome::None,
        }
    }

    /// A panel-context action (a key's, or a leader menu entry's).
    pub fn act(&mut self, action: Action) -> Outcome {
        match Some(action) {
            Some(Action::CursorUp) => self.move_by(-1),
            Some(Action::CursorDown) => self.move_by(1),
            Some(Action::PageUp) => self.move_by(-(self.page.max(1) as isize)),
            Some(Action::PageDown) => self.move_by(self.page.max(1) as isize),
            Some(Action::Home) => self.cursor = 0,
            Some(Action::End) => self.cursor = self.order.len().saturating_sub(1),
            Some(Action::Enter) => match self.why_no_details() {
                Some(why) => self.refuse(why),
                None => self.details = !self.details && self.current().is_some(),
            },
            Some(Action::Quit | Action::Packages) => return Outcome::Close,
            Some(Action::Cancel) => return self.back(),
            _ => {}
        }
        Outcome::None
    }

    /// The keys of the window itself (not typing).
    fn command_key(&mut self, key: &KeyEvent) -> Option<Outcome> {
        match key.code {
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Char('q') => return Some(Outcome::Close),
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('u') => self.request(Verb::Upgrade),
            KeyCode::Char('U') => self.request(Verb::UpgradeAll),
            KeyCode::Char('d') | KeyCode::F(8) | KeyCode::Delete => {
                self.request(Verb::Remove);
            }
            KeyCode::Char('R') => self.request(Verb::Refresh),
            KeyCode::Char('m') => self.next_manager(),
            KeyCode::Char('a') => self.toggle_all(),
            KeyCode::Char('A') => self.start_audit(),
            KeyCode::Char('i') => self.open_prompt(),
            KeyCode::Char('I') => self.request(Verb::Install),
            KeyCode::Char('s' | '>' | '<' | '=') if self.searched.is_some() => {
                self.not_in_results();
            }
            KeyCode::Char('s' | '>') => self.step_sort(1),
            KeyCode::Char('<') => self.step_sort(-1),
            KeyCode::Char('=') => self.reverse_sort(),
            KeyCode::Char('f') => self.full = !self.full,
            KeyCode::Char(' ') => return Some(self.toggle_selected()),
            KeyCode::Char('y') => {
                return Some(match self.current() {
                    // its names are for people, a command takes the id
                    Some(p) if p.kind == Kind::Winget => Outcome::Copy(sanitize(&p.id)),
                    Some(p) => Outcome::Copy(sanitize(&p.name)),
                    None => {
                        let why = self.no_rows();
                        self.refuse(why);
                        Outcome::None
                    }
                });
            }
            KeyCode::Esc => return Some(self.back()),
            _ => return None,
        }
        Some(Outcome::None)
    }

    /// The line to type a search in, with the last one to edit. Not while
    /// the list is read: what is installed comes from it, and a reading dnf
    /// may hold the lock.
    fn open_prompt(&mut self) {
        if let Some(why) = self.why_no_prompt() {
            return self.refuse(why);
        }
        // (over an empty list, what the last run said is all there is to read)
        if !(self.ran && self.current().is_none()) {
            self.hush();
        }
        self.prompt = Some(self.last.clone());
    }

    /// Keys while the search is being typed; `None`: not a key of the input.
    fn prompt_key(&mut self, key: &KeyEvent, plain: bool) -> Option<Outcome> {
        let text = self.prompt.as_mut()?;
        match key.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Enter => {
                let text = self.prompt.take().unwrap_or_default();
                if !text.trim().is_empty() {
                    self.search(text);
                }
            }
            // only Esc and Enter close it: what is typed next is not a key
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) if plain && !c.is_control() => text.push(c),
            // Ctrl and F keys act
            KeyCode::Char(_) => return None,
            // it asks to remove: not in the press that ends the typing
            KeyCode::F(8) => self.prompt = None,
            KeyCode::F(_) => {
                self.prompt = None;
                return None;
            }
            _ => {}
        }
        Some(Outcome::None)
    }

    /// Esc: a check or a search under way, the details, the filter, the
    /// results, then the window.
    fn back(&mut self) -> Outcome {
        if self.working.is_some() || self.ready.is_some() {
            self.working = None;
            self.ready = None;
        } else if self.searching.is_some() {
            self.searching = None;
        } else if self.details {
            self.details = false;
        } else if !self.filter.is_empty() {
            self.set_filter(String::new());
        } else if self.searched.is_some() {
            self.leave_results();
        } else {
            return Outcome::Close;
        }
        Outcome::None
    }

    fn toggle_selected(&mut self) -> Outcome {
        let Some(p) = self.current() else {
            return Outcome::None;
        };
        if !p.usable {
            return Outcome::Notice(
                t(
                    "이름을 명령에 쓸 수 없어 고를 수 없음",
                    "Its name cannot go into a command: not selectable",
                )
                .into(),
            );
        }
        let id = id_of(p);
        if !self.selected.remove(&id) {
            self.selected.insert(id);
        }
        self.move_by(1);
        Outcome::None
    }

    /// Keys while the filter is being typed; `None`: not a key of the input.
    fn typing_key(&mut self, key: &KeyEvent, plain: bool) -> Option<Outcome> {
        let mut filter = self.filter.clone();
        match key.code {
            KeyCode::Esc => {
                self.typing = false;
                filter.clear();
            }
            KeyCode::Enter => self.typing = false,
            KeyCode::Backspace => {
                if filter.pop().is_none() {
                    self.typing = false;
                }
            }
            KeyCode::Char(c) if plain && !c.is_control() => filter.push(c),
            code => {
                return crate::toolwin::end_typing(&mut self.typing, code).then_some(Outcome::None);
            }
        }
        // a text that changes goes to its best match; Esc, which clears it,
        // and Enter stay on the package
        if key.code == KeyCode::Esc || filter == self.filter {
            self.set_filter(filter);
        } else {
            self.filter = filter;
            self.cursor = 0;
            self.top = 0;
            self.rebuild(None);
        }
        Some(Outcome::None)
    }

    fn set_filter(&mut self, filter: String) {
        let keep = self.cursor_key();
        self.filter = filter;
        self.rebuild(keep);
    }

    fn move_by(&mut self, d: isize) {
        let last = self.order.len().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(d).min(last);
    }

    /// The next or the previous sort key, in its own natural order.
    fn step_sort(&mut self, by: isize) {
        const KEYS: [SortKey; 3] = [SortKey::Update, SortKey::Name, SortKey::Kind];
        let at = KEYS.iter().position(|&k| k == self.sort).unwrap_or(0) as isize;
        let keep = self.cursor_key();
        self.sort = KEYS[(at + by).rem_euclid(KEYS.len() as isize) as usize];
        self.reverse = false;
        self.rebuild(keep);
    }

    fn reverse_sort(&mut self) {
        let keep = self.cursor_key();
        self.reverse = !self.reverse;
        self.rebuild(keep);
    }
}

fn compare(a: &Package, b: &Package, key: SortKey) -> Ordering {
    let name = |p: &Package| (p.name.to_lowercase(), p.kind);
    match key {
        SortKey::Update => (a.available.is_none(), name(a)).cmp(&(b.available.is_none(), name(b))),
        SortKey::Name => name(a).cmp(&name(b)),
        SortKey::Kind => (a.kind, name(a)).cmp(&(b.kind, name(b))),
    }
}

/// Whether the name or the id is `needle` (lowercase).
fn exactly(p: &Package, needle: &str) -> bool {
    [&p.name, &p.id].iter().any(|f| f.to_lowercase() == needle)
}

/// Whether the name or the id contains `needle` (lowercase).
fn named(p: &Package, needle: &str) -> bool {
    needle.is_empty()
        || [&p.name, &p.id]
            .iter()
            .any(|f| f.to_lowercase().contains(needle))
}

/// Whether the package shows for the filter: by name or by description.
fn matches(p: &Package, needle: &str) -> bool {
    named(p, needle) || p.description.to_lowercase().contains(needle)
}

fn kind_label(k: Kind) -> &'static str {
    match k {
        Kind::Formula => "formula",
        Kind::Cask => "cask",
        Kind::System => t("시스템", "system"),
        Kind::Winget => "winget",
        Kind::Npm => "npm",
        Kind::Pipx => "pipx",
        Kind::Uv => "uv",
    }
}

/// How many packages have a newer version, never "none" when that was not
/// read.
fn update_text(p: &PackagesPane) -> String {
    let n = p.rows.iter().filter(|r| r.available.is_some()).count();
    if !p.checked {
        return match n {
            0 => t("업데이트 확인 안 됨", "updates not checked").into(),
            _ => crate::tr!("업데이트 {n}개 이상", "at least {n} updates"),
        };
    }
    let count = crate::tr!("업데이트 {n}개", "{n} updates");
    if p.held_back {
        format!("{count} {}", t("(잠긴 것 제외)", "(held ones aside)"))
    } else {
        count
    }
}

fn sort_label(k: SortKey) -> &'static str {
    match k {
        SortKey::Update => t("업데이트", "updates"),
        SortKey::Name => t("이름", "name"),
        SortKey::Kind => t("종류", "kind"),
    }
}

/// How many were found: never "none" for what was not searched or failed.
fn found_text(p: &PackagesPane, found: &Searched) -> String {
    if found.error.is_some() {
        return t("검색 실패", "search failed").into();
    }
    if !found.asked {
        return t("검색하지 않음", "not searched").into();
    }
    let (all, n) = (found.total, p.rows.len());
    let count = if p.filter.is_empty() {
        n.to_string()
    } else {
        format!("{}/{n}", p.order.len())
    };
    if all > n {
        crate::tr!("{all}개 중 {count}개", "{count} of {all} found")
    } else {
        crate::tr!("{count}개 찾음", "{count} found")
    }
}

/// Keep the yes in `file`. Best effort: it is asked again otherwise.
fn remember(file: &Path) {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name()) else {
        return;
    };
    if crate::config::make_cache_dir(dir).is_err() {
        return;
    }
    // (for root, where its links were seen to lead)
    if let Ok(dir) = crate::config::real_dir(dir) {
        // never through a link that is there already
        let new = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(name));
        drop(new);
    }
}

fn audit_offline() -> String {
    crate::config::offline_msg(t(
        "취약점을 확인하지 않음 (OSV.dev에 물음)",
        "vulnerabilities are not looked for (it asks OSV.dev)",
    ))
}

/// Where a yes to telling the registry `to` what npm has installed on
/// `computer` (`None`: this one) is kept: beside `file`. No name of either
/// is in it.
fn npm_consent(file: &Path, computer: Option<&str>, to: &str) -> PathBuf {
    let mut sum = crate::checksum::Sha256::new();
    // (which computer it is comes first: a server can have any name)
    let of = match computer {
        Some(server) => format!("server\n{server}\n{to}"),
        None => format!("here\n{to}"),
    };
    sum.update(of.as_bytes());
    let name = sum.finalize_hex();
    file.with_file_name(format!("npm-send-{}", &name[..32]))
}

fn winget_offline() -> String {
    crate::config::offline_msg(t(
        "winget을 쓰지 않음 (Microsoft의 서버에 물음)",
        "winget is not used (it asks Microsoft's servers)",
    ))
}

fn stopped_search() -> String {
    crate::config::offline_msg(t(
        "하던 확인을 끝냄: i로 다시 찾으세요",
        "what was being looked for was stopped: look again with i",
    ))
}

fn still_reading() -> String {
    t(
        "목록을 읽는 중: 다 읽은 뒤에 다시 누르세요",
        "Still reading the list: press again when it is there",
    )
    .into()
}

/// What an audit's title says: never a count for one that failed or did not
/// look at all and found nothing.
fn audit_text(p: &PackagesPane, found: &Searched, all: bool) -> String {
    let n = p.rows.len();
    if found.error.is_some() {
        t("검사 실패", "check failed").into()
    } else if n == 0 && (!all || matches!(found.audit, Some((Some(0), _)))) {
        t("다 검사하지 못함", "not all checked").into()
    } else {
        crate::tr!("{n}개에 있음", "{n} affected")
    }
}

/// Why an audit's list is empty.
fn audit_empty(p: &PackagesPane, checked: Option<usize>, complete: bool) -> String {
    match checked {
        Some(n) if complete && n > 0 && p.manager == Some(Manager::Brew) => crate::tr!(
            "검사한 {n}개에서 알려진 취약점을 찾지 못함 (없다는 보장은 아님)",
            "No known vulnerabilities in the {n} checked (no guarantee there are none)"
        ),
        Some(n) if complete && n > 0 => {
            crate::tr!(
                "설치된 {n}개에 대기 중인 보안 업데이트 없음",
                "No security updates pending for the {n} installed"
            )
        }
        _ => t(
            "찾은 취약점 없음 · 다 검사하지 못함",
            "Nothing found, but not all was checked",
        )
        .into(),
    }
}

/// Under this many columns an audit's rows are the name and what was found.
const NARROW: usize = 48;

/// An audit's row where there is room for two things only. What was found
/// begins with how many and how bad.
fn narrow_row(mark: char, name: &str, said: &str, width: usize) -> String {
    let nw = width.saturating_sub(4) * 45 / 100;
    let name = fit_width(&sanitize(name), nw);
    fit_width(&format!(" {mark} {name} {}", sanitize(said)), width)
}

/// The title: manager, computer, counts, and what narrows or orders the list.
pub fn title_text(p: &PackagesPane, width: usize) -> String {
    let mut parts = vec![t("패키지", "Packages").to_string()];
    parts.extend(p.manager.map(|m| m.name().to_string()));
    parts.push(match &p.host {
        Some(h) => sanitize(h),
        None => t("이 컴퓨터", "this computer").into(),
    });
    let mut count_at = None;
    if let Some(found) = &p.searched {
        if let Some((_, complete)) = found.audit {
            count_at = Some(parts.len());
            parts[0] = t("취약점", "Audit").to_string();
            parts.push(audit_text(p, found, complete));
        } else {
            parts[0] = t("검색", "Search").to_string();
            parts.push(format!(
                "/{}",
                crate::dialog::middle(&sanitize(&found.text), 24)
            ));
            parts.push(found_text(p, found));
        }
    } else if p.error.is_none() && !(p.loading() && p.rows.is_empty()) {
        let left_out = p.left_out();
        let all = p.rows.len() - left_out;
        let count = if p.filter.is_empty() {
            all.to_string()
        } else {
            format!("{}/{all}", p.order.len())
        };
        parts.push(crate::tr!("{count}개", "{count} packages"));
        if left_out > 0 {
            parts.push(crate::tr!(
                "의존성 {left_out}개 숨김 (a)",
                "{left_out} dependencies hidden (a)"
            ));
        }
        parts.push(update_text(p));
    }
    let n = p.selected_count();
    if n > 0 {
        let hidden = p.hidden_selected_count();
        parts.push(match hidden {
            0 => crate::tr!("선택 {n}", "{n} selected"),
            _ => crate::tr!("선택 {n}, 숨김 {hidden}", "{n} selected, {hidden} hidden"),
        });
    }
    if !p.filter.is_empty() {
        let filter = sanitize(&p.filter);
        parts.push(match p.searched {
            // `/word` is what was searched for there
            Some(_) => crate::tr!("거르기 {filter}", "filter {filter}"),
            None => format!("/{filter}"),
        });
    }
    if p.searched.is_none() && (p.sort, p.reverse) != (SortKey::Update, false) {
        let arrow = if p.reverse { "↑" } else { "↓" };
        parts.push(format!("{arrow}{}", sort_label(p.sort)));
    }
    if p.loading() {
        parts.push(t("읽는 중", "loading").into());
    }
    if p.auditing() {
        parts.push(t("검사 중", "auditing").into());
    } else if p.looks_for_newer() {
        parts.push(t("새 버전 확인 중", "checking for newer").into());
    } else if p.searching() {
        parts.push(t("검색 중", "searching").into());
    }
    if p.checking() {
        parts.push(t("확인 중", "checking").into());
    }
    // each Node of nvm or fnm has its own
    if let Some(setup) = p.npm.as_ref().filter(|s| !s.root.is_empty()) {
        parts.push(crate::dialog::middle(&sanitize(&setup.root), 40));
    }
    // in a narrow window an audit's count comes before what is cut off
    if let Some(at) = count_at
        && parts.join(" · ").width() + 2 > width
    {
        let count = parts.remove(at);
        parts.insert(1, count);
    }
    fit_width(&format!(" {} ", parts.join(" · ")), width)
}

/// The key hint for the footer. `inside`: the details are open; `several`:
/// there is another manager to go to; `menu`: the leader key.
pub fn hint(
    width: usize,
    menu: Option<char>,
    inside: bool,
    several: bool,
    results: bool,
    audit: bool,
    manager: Option<Manager>,
) -> String {
    let npm = manager == Some(Manager::Npm);
    let out = if inside {
        t("위로", "up")
    } else if results {
        t("목록", "list")
    } else {
        t("닫기", "close")
    };
    let mut items = if results {
        vec![
            (6, "Enter".into(), t("자세히", "details")),
            (2, "I".into(), t("설치", "install")),
            (3, "i".into(), t("다시 검색", "search again")),
            (5, "Space".into(), t("선택", "select")),
            (4, "/".into(), t("거르기", "filter")),
            (7, "f".into(), t("전체", "full")),
            (8, "y".into(), t("이름 복사", "copy name")),
        ]
    } else {
        vec![
            (8, "Enter".into(), t("자세히", "details")),
            (6, "f".into(), t("전체", "full")),
            (4, "/".into(), t("거르기", "filter")),
            (3, "u".into(), t("업그레이드", "upgrade")),
            (15, "a".into(), t("의존성", "dependencies")),
            (16, "A".into(), t("취약점", "audit")),
            (5, "d".into(), t("삭제", "remove")),
            (2, "i".into(), t("검색", "search")),
            (7, "U".into(), t("전부", "all")),
            (10, "r".into(), t("다시 읽기", "reload")),
            (
                11,
                "R".into(),
                if npm {
                    t("새 버전", "newer")
                } else {
                    t("색인", "index")
                },
            ),
            (12, "Space".into(), t("선택", "select")),
            (13, "s".into(), t("정렬", "sort")),
            (14, "y".into(), t("이름 복사", "copy name")),
        ]
    };
    if audit {
        items.retain(|i| i.1 != "I");
    }
    if npm {
        // it cannot
        items.retain(|i| i.1 != "A");
    }
    if manager.is_some_and(|m| m.py().is_some()) {
        items.retain(|i| i.1 != "A" && i.1 != "R" && i.1 != "U");
    }
    if several && !results {
        items.push((9, "m".into(), t("관리자", "manager")));
    }
    items.push((0, "Esc".into(), out));
    // last, as it has the rest
    if let Some(c) = menu {
        items.push((1, c.to_string(), t("메뉴", "menu")));
    }
    crate::toolwin::hint_line(&items, width, true)
}

/// Narrower than this a column goes for the names: the kind from the list, the
/// description from the results (Enter tells both).
const ALL_FROM: usize = 48;

/// The widths of the name, the installed and the newer version; the kind's
/// column is [`KIND_WIDTH`].
fn cols_for(width: usize) -> (usize, usize, usize) {
    // the marker, the kind and the gaps are fixed
    let kind = if width < ALL_FROM { 0 } else { KIND_WIDTH + 1 };
    let rest = width.saturating_sub(5 + kind);
    let name = rest * 46 / 100;
    let installed = (rest - name) / 2;
    (name, installed, rest - name - installed)
}

const KIND_WIDTH: usize = 7;

fn line_of(mark: char, cells: [&str; 4], cols: (usize, usize, usize), width: usize) -> String {
    let (nw, iw, aw) = cols;
    let text = format!(
        " {mark} {} {} {} {}",
        fit_width(&sanitize(cells[0]), nw),
        fit_width(&sanitize(cells[1]), iw),
        fit_width(&sanitize(cells[2]), aw),
        sanitize(cells[3]),
    );
    fit_width(&text, width)
}

/// `known`: a blank new version means there is none. Where the column has no
/// room, the mark says that it is not known.
fn row_text(p: &Package, selected: bool, known: bool, width: usize) -> String {
    let unknown = if known { "" } else { "?" };
    let newer = p.available.as_deref().unwrap_or(unknown);
    let mark = if p.available.is_none() && !known && cols_for(width).2 == 0 {
        '?'
    } else if selected {
        '*'
    } else {
        ' '
    };
    let cells = [p.name.as_str(), &p.installed, newer, kind_label(p.kind)];
    line_of(mark, cells, cols_for(width), width)
}

/// The widths of the name, "installed" and the description of the results.
fn found_cols(width: usize) -> (usize, usize, usize) {
    let rest = width.saturating_sub(6 + KIND_WIDTH);
    if width < ALL_FROM {
        let installed = rest.min(8);
        return (rest - installed, installed, 0);
    }
    let name = rest * 34 / 100;
    let installed = (rest / 5).min(12);
    (name, installed, rest - name - installed)
}

/// What "installed" says of a found package: its version where one is
/// known.
fn there_text(p: &Package, there: There) -> String {
    match there {
        There::Yes if !p.installed.is_empty() => p.installed.clone(),
        There::Yes => t("예", "yes").into(),
        There::No => t("아니오", "no").into(),
        There::Unknown => "?".into(),
        There::Other(arch) => crate::tr!("{arch}만", "{arch} only"),
    }
}

fn found_row(p: &Package, selected: bool, there: There, width: usize) -> String {
    let installed = there_text(p, there);
    let mark = if selected { '*' } else { ' ' };
    let cells = [
        p.name.as_str(),
        installed.as_str(),
        &p.description,
        kind_label(p.kind),
    ];
    line_of(mark, cells, found_cols(width), width)
}

/// `text` in lines of at most `width` columns, broken at spaces where it can.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(2);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_word_bounds() {
        if !line.is_empty() && line.width() + word.width() > width {
            lines.push(line.trim_end().to_string());
            line = String::new();
        }
        if line.is_empty() && word.trim().is_empty() {
            continue;
        }
        if word.width() <= width {
            line.push_str(word);
            continue;
        }
        for g in word.graphemes(true) {
            if line.width() + g.width() > width {
                lines.push(std::mem::take(&mut line));
            }
            line.push_str(g);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// What is to be said about the list: it stands above the rows.
/// Each with whether it is a warning.
fn note_lines(p: &PackagesPane, width: usize) -> Vec<(String, bool)> {
    let mut notes = p.said.clone();
    if p.checking() {
        notes.push(t("확인 중… (Esc 취소)", "Checking… (Esc cancels)").into());
    }
    if p.auditing() {
        notes.push(if p.manager == Some(Manager::Brew) {
            t(
                "검사 중… 설치한 formula의 이름과 버전을 OSV.dev에 물음 (Esc 취소)",
                "Checking… asks OSV.dev about installed formulae (Esc cancels)",
            )
            .into()
        } else {
            t("검사 중… (Esc 취소)", "Checking… (Esc cancels)").into()
        });
    } else if p.looks_for_newer() {
        notes.push(
            t(
                "새 버전 확인 중… (Esc 취소)",
                "Checking for newer versions… (Esc cancels)",
            )
            .into(),
        );
    } else if p.searching() {
        notes.push(t("검색 중… (Esc 취소)", "Searching… (Esc cancels)").into());
    }
    if let Some(found) = &p.searched {
        notes.extend(found.notes.iter().cloned());
    } else if p.npm.is_some() && !p.checked && p.notes.is_empty() {
        // nobody was asked yet
        if !p.looks_for_newer() {
            notes.push(
                t(
                    "새 버전은 아직 확인하지 않음: R (npm 저장소에 물음)",
                    "Not checked for newer versions: R (asks the npm registry)",
                )
                .into(),
            );
        }
    } else if !p.checked && !p.rows.is_empty() && !p.manager.is_some_and(|m| m.py().is_some()) {
        notes.push(
            t(
                "새 버전을 다 확인하지 못함 (?: 알 수 없음)",
                "Newer versions not all checked (?: unknown)",
            )
            .to_string(),
        );
    }
    if p.searched.is_none() {
        notes.extend(p.notes.iter().cloned());
    }
    let width = width.saturating_sub(1);
    let done = p.done.iter().flat_map(|d| wrap(&sanitize(d), width));
    let wrapped = |n: &String| wrap(&format!("! {}", sanitize(n)), width);
    let warnings = notes.iter().flat_map(wrapped).map(|l| (l, true));
    done.map(|l| (l, false)).chain(warnings).collect()
}

/// What a search tells of a package.
fn found_lines(p: &Package, there: There, width: usize) -> Vec<String> {
    let installed = match there {
        There::Unknown => t("알 수 없음", "unknown").into(),
        _ => sanitize(&there_text(p, there)),
    };
    let usable = if p.usable {
        t("예", "yes")
    } else {
        t("아니오", "no")
    };
    let text = [
        format!("{}: {}", t("이름", "Name"), sanitize(&p.name)),
        format!("ID: {} · {}", sanitize(&p.id), kind_label(p.kind)),
        format!(
            "{}: {installed} · {}: {usable}",
            t("설치됨", "Installed"),
            t("명령에 사용", "Usable in commands"),
        ),
        sanitize(&p.description),
    ];
    // only an audit's row has one
    let mended = p.available.as_deref();
    let mended = mended.map(|v| format!("{}: {}", t("수정 버전", "Fixed in"), sanitize(v)));
    text.iter()
        .chain(mended.iter())
        .flat_map(|l| wrap(l, width.saturating_sub(1)))
        .collect()
}

/// Every field of a package.
fn detail_lines(p: &Package, checked: bool, held_back: bool, width: usize) -> Vec<String> {
    let yes = |b: bool| {
        if b {
            t("예", "yes")
        } else {
            t("아니오", "no")
        }
    };
    let newer = match &p.available {
        Some(v) => sanitize(v),
        None if checked && !held_back => t("없음", "none").into(),
        None => t("알 수 없음", "unknown").into(),
    };
    let text = [
        format!("{}: {}", t("이름", "Name"), sanitize(&p.name)),
        format!("ID: {} · {}", sanitize(&p.id), kind_label(p.kind)),
        format!(
            "{}: {} · {}: {newer}",
            t("설치됨", "Installed"),
            sanitize(&p.installed),
            t("새 버전", "New"),
        ),
        format!(
            "{}: {} · {}: {} · {}: {}",
            t("고정", "Pinned"),
            yes(p.pinned),
            t("명령에 사용", "Usable in commands"),
            yes(p.usable),
            t("같은 ID", "Same ID"),
            p.versions_of_id,
        ),
        sanitize(&p.description),
    ];
    text.iter()
        .flat_map(|l| wrap(l, width.saturating_sub(1)))
        .collect()
}

/// The question before names are sent, and what its bottom line says.
fn send_text(what: &Sends) -> (String, String) {
    match what {
        Sends::Vulns => (
            t(
                "설치한 formula의 이름과 버전을 OSV.dev에 보낼까요? 동의는 기억하며 서버 패널에도 씁니다. y 보내기, 다른 키 취소",
                "Send installed formula names and versions to OSV.dev? A yes is remembered, for server panels too. y sends, else cancels",
            )
            .into(),
            t(
                "y: OSV.dev에 보내기 · 다른 키: 취소",
                "y: send to OSV.dev · else: cancel",
            )
            .into(),
        ),
        Sends::Newer(hosts) => {
            let to = hosts.iter().map(|h| sanitize(h)).collect::<Vec<_>>();
            let to = to.join(", ");
            (
                crate::tr!(
                    "{to}: 이 npm 저장소에 전역 패키지의 이름을 보내 새 버전을 확인할까요? 파일로 설치한 것의 이름도 갈 수 있음. 동의는 이 컴퓨터(서버)와 저장소에만 기억함. y 보내기, 다른 키 취소",
                    "{to}: send the names of the global packages to this npm registry to check for newer versions? Names of ones installed from a file may go too. A yes is remembered for this computer or server and registry. y sends, else cancels"
                ),
                t("y: 이름 보내기 · 다른 키: 취소", "y: send names · else: cancel").into(),
            )
        }
    }
}

/// The question alone in the box, and the bottom line says its keys. Gives
/// whether all of it could be shown.
fn render_question(
    frame: &mut Frame,
    inner: Rect,
    what: &Sends,
    base: Style,
    theme: &Theme,
) -> bool {
    let w = usize::from(inner.width);
    let room = usize::from(inner.height).saturating_sub(1);
    let (mut question, mut keys) = send_text(what);
    let seen = wrap(&question, w.saturating_sub(2)).len() <= room;
    if !seen {
        question = t(
            "창이 작아 질문을 다 보일 수 없음: 창을 키우세요",
            "Too small to show the question: enlarge the window",
        )
        .into();
        keys = t("아무 키: 취소", "any key: cancel").into();
    }
    let warning = base.fg(theme.error);
    let mut lines: Vec<Line> = wrap(&question, w.saturating_sub(2))
        .iter()
        .take(room)
        .map(|l| Line::styled(fit_width(&format!(" {l}"), w), warning))
        .collect();
    lines.resize(room, Line::styled(" ".repeat(w), base));
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    lines.push(Line::styled(fit_width(&format!(" {keys}"), w), bar));
    frame.render_widget(Paragraph::new(lines), inner);
    seen
}

pub fn render(frame: &mut Frame, area: Rect, pane: &mut PackagesPane, theme: &Theme, hint: &str) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let base = Style::default().fg(theme.fg).bg(theme.preview_bg);
    let border_style = Style::default()
        .fg(theme.border_active)
        .bg(theme.preview_bg)
        .add_modifier(Modifier::BOLD);
    let title = title_text(pane, usize::from(area.width).saturating_sub(2));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(title.trim_end().to_string())
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = usize::from(inner.width);
    let height = usize::from(inner.height);
    if let Some(what) = &pane.to_send {
        pane.send_seen = render_question(frame, inner, what, base, theme);
        return;
    }
    let text_line = |s: &str, style: Style| Line::styled(fit_width(&format!(" {s}"), w), style);
    // the hint is below
    let room = height.saturating_sub(1);
    let mut notes = note_lines(pane, w);
    let most = (room / 2).max(1);
    // the first line, that not all was checked, stays however low it is
    if notes.len() > most && most == 1 {
        notes.truncate(1);
    } else if notes.len() > most {
        let more = notes.len() - (most - 1);
        notes.truncate(most - 1);
        notes.push((crate::tr!("! … {more}줄 더", "! … {more} more lines"), true));
    }
    let warning = base.fg(theme.error);
    let mut lines: Vec<Line> = notes
        .iter()
        .map(|(n, warns)| text_line(n, if *warns { warning } else { base }))
        .collect();
    let results = pane.searched.is_some();
    let (third, cols) = if results {
        (t("설명", "Description"), found_cols(w))
    } else {
        (t("새 버전", "New"), cols_for(w))
    };
    let header = [
        t("이름", "Name"),
        t("설치됨", "Installed"),
        third,
        t("종류", "Kind"),
    ];
    let narrow = pane.in_audit() && w < NARROW;
    let header = if narrow {
        narrow_row(' ', header[0], header[2], w)
    } else {
        line_of(' ', header, cols, w)
    };
    lines.push(Line::styled(header, base.add_modifier(Modifier::BOLD)));
    let mut body = room.saturating_sub(lines.len());
    let details = match pane.current() {
        Some(p) if pane.details => {
            let mut d = if let Some(found) = &pane.searched {
                found_lines(p, found.there(p), w)
            } else {
                // of a linked folder no registry was asked
                let asked = pane.checked && !(p.kind == Kind::Npm && p.pinned);
                detail_lines(p, asked, pane.held_back, w)
            };
            // at least a few rows of the list stay
            d.truncate(body.saturating_sub(4));
            d
        }
        _ => Vec::new(),
    };
    if !details.is_empty() {
        body -= details.len() + 1;
    }
    pane.page = body.max(1);
    pane.top = pane.top.min(pane.order.len().saturating_sub(body.max(1)));
    if pane.cursor < pane.top {
        pane.top = pane.cursor;
    } else if body > 0 && pane.cursor >= pane.top + body {
        pane.top = pane.cursor + 1 - body;
    }
    let end = lines.len() + body;
    let list = spots::rows(inner, lines.len(), body);
    spots::note_lines(list, pane.top, pane.cursor, pane.order.len());
    for pos in pane.top..(pane.top + body).min(pane.order.len()) {
        let p = &pane.rows[pane.order[pos]];
        let selected = pane.selected.contains(&id_of(p));
        let there = pane.searched.as_ref().map(|s| s.there(p));
        let style = if pos == pane.cursor {
            Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg)
        } else if selected {
            base.fg(theme.selected)
        } else if !p.usable {
            base.fg(theme.hidden)
        } else if p.available.is_some() || there == Some(There::Yes) {
            base.fg(theme.exec)
        } else {
            base
        };
        let text = match there {
            Some(_) if narrow => {
                let mark = if selected { '*' } else { ' ' };
                narrow_row(mark, &p.name, &p.description, w)
            }
            Some(there) => found_row(p, selected, there, w),
            None => row_text(p, selected, pane.checked && !pane.held_back, w),
        };
        lines.push(Line::styled(text, style));
    }
    if pane.order.is_empty() {
        let message = pane.no_rows();
        for m in wrap(&message, w.saturating_sub(1)).iter().take(body) {
            lines.push(text_line(m, base));
        }
    }
    while lines.len() < end {
        lines.push(Line::styled(" ".repeat(w), base));
    }
    if !details.is_empty() {
        let rule = format!("─ {} ", t("자세히", "Details"));
        let rest = "─".repeat(w.saturating_sub(rule.width()));
        lines.push(Line::styled(fit_width(&(rule + &rest), w), border_style));
        lines.extend(details.iter().map(|d| text_line(d, base)));
    }
    let bar = Style::default().fg(theme.status_fg).bg(theme.status_bg);
    let foot = if let Some(text) = &pane.prompt {
        let head = format!(" {}: ", t("검색", "Search"));
        let keys = t(" · Enter 검색 · Esc 취소", " · Enter search · Esc cancel");
        crate::ui::typing_foot(&head, &sanitize(text), keys, w)
    } else if pane.typing {
        crate::ui::typing_foot(
            " /",
            &sanitize(&pane.filter),
            t(" · Enter 확인 · Esc 지우기", " · Enter ok · Esc clear"),
            w,
        )
    } else {
        format!(" {hint}")
    };
    lines.truncate(room);
    lines.push(Line::styled(fit_width(&foot, w), bar));
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::packages_run::Unavailable;
    use crate::packages_run::fake::{Fake, out};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::sync::atomic::Ordering as AtOrd;
    use std::time::{Duration, Instant};

    #[test]
    fn a_package_installed_for_another_architecture_only_says_which() {
        let p = Package {
            name: "libwine".into(),
            id: "libwine".into(),
            kind: Kind::System,
            installed: String::new(),
            available: None,
            description: String::new(),
            pinned: false,
            usable: true,
            versions_of_id: 1,
            requested: true,
        };
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            assert_eq!(there_text(&p, There::Other("i386")), "i386만");
            assert_eq!(there_text(&p, There::Yes), "예");
        });
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(there_text(&p, There::Other("i386")), "i386 only");
        });
    }

    fn km() -> Keymap {
        Keymap::preset("mdir").unwrap()
    }

    fn th() -> Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn press(p: &mut PackagesPane, code: KeyCode) -> Outcome {
        p.key(key(code), &km())
    }

    fn ch(p: &mut PackagesPane, c: char) -> Outcome {
        // a question is answered once it is on the screen
        if p.asks_to_send() {
            draw(p, 120, 30);
        }
        press(p, KeyCode::Char(c))
    }

    fn wait(p: &mut PackagesPane, what: &str, ok: impl Fn(&PackagesPane) -> bool) {
        let start = Instant::now();
        while !ok(p) {
            assert!(start.elapsed() < Duration::from_secs(30), "{what}");
            p.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn read(p: &mut PackagesPane) {
        wait(p, "the list", |p| !p.loading());
    }

    fn open(f: &Arc<Fake>) -> PackagesPane {
        let mut p = PackagesPane::open(f.clone());
        read(&mut p);
        p
    }

    const INSTALLED: [(&str, &str); 4] = [
        ("ripgrep", "15.1.0"),
        ("freetds", "1.6.5"),
        ("zulu", "8.0.504"),
        ("한글이름이아주긴패키지입니다정말로", "1.0"),
    ];

    fn fake() -> Arc<Fake> {
        Fake::brew(&INSTALLED, &[("zulu", "8.0.514"), ("freetds", "1.6.6")])
    }

    fn names(p: &PackagesPane) -> Vec<String> {
        p.shown().iter().map(|p| p.name.clone()).collect()
    }

    fn draw(p: &mut PackagesPane, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            let hint = hint(
                usize::from(w) - 3,
                Some('\\'),
                p.details(),
                p.several(),
                p.in_results(),
                p.in_audit(),
                p.manager(),
            );
            render(f, f.area(), p, &th(), &hint);
        })
        .unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += if unicode_width::UnicodeWidthStr::width(sym) > 1 {
                        2
                    } else {
                        1
                    };
                }
                row + "\n"
            })
            .collect()
    }

    #[test]
    fn packages_with_an_update_come_first() {
        let p = open(&fake());
        assert_eq!(names(&p)[..2], ["freetds", "zulu"]);
        assert_eq!(p.error(), None);
    }

    #[test]
    fn packages_title_says_manager_computer_and_counts() {
        with_lang(Lang::Ko, || {
            let p = open(&fake());
            assert_eq!(
                title_text(&p, 200).trim(),
                "패키지 · brew · 이 컴퓨터 · 4개 · 업데이트 2개"
            );
        });
        with_lang(Lang::En, || {
            let mut f = fake();
            Arc::get_mut(&mut f).unwrap().host = Some("web\u{202e}1".into());
            let p = open(&f);
            assert_eq!(
                title_text(&p, 200).trim(),
                "Packages · brew · web?1 · 4 packages · 2 updates"
            );
        });
    }

    #[test]
    fn packages_unread_newer_versions_never_read_as_no_updates() {
        with_lang(Lang::Ko, || {
            let f = fake();
            *f.outdated.lock().unwrap() = out(1, "", "Error: offline");
            let mut p = open(&f);
            let title = title_text(&p, 200);
            assert!(title.contains("업데이트 확인 안 됨"), "{title}");
            assert!(!title.contains("업데이트 0"), "{title}");
            for (w, h) in [(80, 24), (50, 24)] {
                let text = draw(&mut p, w, h);
                assert!(text.contains("확인하지 못함"), "{text}");
                assert!(text.contains("offline"), "{text}");
                let row = text.lines().find(|l| l.contains("ripgrep")).unwrap();
                assert!(row.contains(" ? "), "{row}");
            }
        });
    }

    #[test]
    fn packages_snapshot_80x24_120x40_and_narrow() {
        with_lang(Lang::Ko, || {
            let mut p = open(&fake());
            ch(&mut p, ' ');
            for (w, h) in [(80, 24), (120, 40), (50, 20)] {
                let text = draw(&mut p, w, h);
                for l in text.lines() {
                    assert_eq!(l.width(), usize::from(w), "{w}: {l}");
                }
                assert!(text.contains("패키지 · brew"), "{text}");
                for head in ["이름", "설치됨", "새 버전", "종류"] {
                    assert!(text.contains(head), "{w} {head}\n{text}");
                }
                let row = text.lines().find(|l| l.contains("freetds")).unwrap();
                assert!(
                    row.contains("*") && row.contains("1.6.5") && row.contains("1.6.6"),
                    "{row}"
                );
                assert!(row.contains("formula"), "{row}");
                // a long Hangul name is cut by width
                assert!(
                    text.contains("한글") && text.contains('…') == (w < 100),
                    "{text}"
                );
                assert!(text.contains("i:검색"), "{text}");
                // (a narrower window is the whole screen anyway)
                assert!(w < 80 || text.contains("f:전체"), "{text}");
            }
        });
    }

    #[test]
    fn packages_filter_sort_and_selection_by_id() {
        let f = fake();
        let mut p = open(&f);
        // zulu
        press(&mut p, KeyCode::Down);
        ch(&mut p, ' ');
        assert_eq!(p.selected_count(), 1);
        ch(&mut p, '/');
        for c in "rip".chars() {
            ch(&mut p, c);
        }
        assert_eq!(names(&p), ["ripgrep"]);
        assert_eq!(p.selected_count(), 1, "kept under the filter");
        press(&mut p, KeyCode::Enter);
        assert!(!p.typing());
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::None);
        assert_eq!(names(&p).len(), 4);
        ch(&mut p, 's');
        assert_eq!(p.sort(), (SortKey::Name, false));
        assert_eq!(names(&p)[..3], ["freetds", "ripgrep", "zulu"]);
        ch(&mut p, '=');
        assert_eq!(names(&p)[3], "freetds");
        ch(&mut p, '>');
        assert_eq!(p.sort(), (SortKey::Kind, false));
        ch(&mut p, '<');
        ch(&mut p, '<');
        assert_eq!(p.sort(), (SortKey::Update, false));
        ch(&mut p, 'r');
        read(&mut p);
        assert_eq!(p.selected_count(), 1, "kept across the re-read");
        // gone from the list: no longer selected
        *f.installed.lock().unwrap() = out(
            0,
            &crate::packages_run::fake::formulae(&[("ripgrep", "1")]),
            "",
        );
        ch(&mut p, 'r');
        read(&mut p);
        assert_eq!(p.selected_count(), 0);
        assert_eq!(press(&mut p, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn packages_other_letters_are_neither_filter_nor_command() {
        let f = fake();
        let mut p = open(&f);
        let asked = f.asked();
        for c in ['z', 'x'] {
            assert_eq!(ch(&mut p, c), Outcome::None, "{c}");
        }
        assert_eq!(p.filter(), "");
        assert!(!p.loading() && f.asked() == asked);
    }

    #[test]
    fn packages_each_change_of_the_filter_goes_to_the_best_match() {
        // one that matches half-way has an update, so it is above by the sort
        let f = Fake::brew(
            &[("base-passwd", "1"), ("passwd", "1"), ("zsh", "1")],
            &[("base-passwd", "2")],
        );
        let mut p = open(&f);
        let at = |p: &PackagesPane| p.current().unwrap().name.clone();
        ch(&mut p, '/');
        for c in "passwd".chars() {
            ch(&mut p, c);
            assert_eq!(at(&p), names(&p)[0]);
        }
        assert_eq!(names(&p), ["passwd", "base-passwd"]);
        assert_eq!(at(&p), "passwd");
        // Enter keeps the text and the row
        press(&mut p, KeyCode::Enter);
        assert_eq!(at(&p), "passwd");
        press(&mut p, KeyCode::Down);
        assert_eq!(at(&p), "base-passwd");
        // clearing keeps the package
        press(&mut p, KeyCode::Esc);
        assert_eq!((p.filter(), at(&p).as_str()), ("", "base-passwd"));
        ch(&mut p, '/');
        ch(&mut p, 'z');
        ch(&mut p, 's');
        press(&mut p, KeyCode::Esc);
        assert_eq!((p.filter(), at(&p).as_str()), ("", "zsh"));
    }

    #[test]
    fn packages_enter_shows_every_field_and_esc_leaves_it_first() {
        with_lang(Lang::Ko, || {
            let mut p = open(&fake());
            press(&mut p, KeyCode::Enter);
            assert!(p.details());
            for (w, h) in [(80, 24), (50, 24)] {
                let text = draw(&mut p, w, h);
                for part in [
                    "ID",
                    "freetds",
                    "formula",
                    "1.6.5",
                    "1.6.6",
                    "the freetds package",
                    "고정",
                    "명령",
                    "같은 ID",
                    "Esc 위로",
                ] {
                    assert!(
                        text.contains(part) || text.contains(&part.replace(' ', ":")),
                        "{w} {part}\n{text}"
                    );
                }
            }
            // it follows the cursor
            press(&mut p, KeyCode::Down);
            assert!(draw(&mut p, 80, 24).contains("the zulu package"));
            assert_eq!(press(&mut p, KeyCode::Esc), Outcome::None);
            assert!(!p.details());
        });
    }

    #[test]
    fn packages_y_copies_the_name() {
        let mut p = open(&fake());
        assert_eq!(ch(&mut p, 'y'), Outcome::Copy("freetds".into()));
    }

    #[test]
    fn packages_no_manager_and_a_failed_read_say_why_and_r_tries_again() {
        with_lang(Lang::Ko, || {
            let mut p = PackagesPane::open(Arc::new(Unavailable));
            read(&mut p);
            let text = draw(&mut p, 80, 24);
            assert!(text.contains("패키지 관리자를 찾을 수 없음"), "{text}");
            assert!(!text.contains("업데이트 0"), "{text}");

            let f = fake();
            *f.managers.lock().unwrap() =
                Err(PackagesError::Other("SSH 연결이 끊김: reset".into()));
            let mut p = open(&f);
            assert!(draw(&mut p, 80, 24).contains("SSH 연결이 끊김: reset"));
            *f.managers.lock().unwrap() = Ok(vec![Manager::Brew]);
            ch(&mut p, 'r');
            read(&mut p);
            assert_eq!(names(&p).len(), 4);
            *f.installed.lock().unwrap() = out(1, "", "Error: broken");
            ch(&mut p, 'r');
            read(&mut p);
            assert!(names(&p).is_empty());
            let text = draw(&mut p, 80, 24);
            assert!(text.contains("Error: broken"), "{text}");
        });
    }

    #[test]
    fn packages_m_goes_to_the_next_manager_and_drops_the_late_answer() {
        let f = fake();
        *f.managers.lock().unwrap() = Ok(vec![Manager::Brew, Manager::Apt]);
        *f.apt.lock().unwrap() = "installed\tinstall\tbash\tamd64\t5.2\tshell\n".into();
        f.hold.store(true, AtOrd::SeqCst);
        let mut p = PackagesPane::open(f.clone());
        wait(&mut p, "brew is asked", |p| p.several() && f.asked() == 1);
        ch(&mut p, 'm');
        wait(&mut p, "brew's reader stops", |_| {
            f.stopped.load(AtOrd::SeqCst) == 1
        });
        read(&mut p);
        assert_eq!(p.manager(), Some(Manager::Apt));
        assert_eq!(p.shown().len(), 1);
        assert_eq!(p.error(), None);
        assert!(p.several());
    }

    #[test]
    fn packages_a_closed_window_stops_its_reader() {
        let f = fake();
        f.hold.store(true, AtOrd::SeqCst);
        let mut p = PackagesPane::open(f.clone());
        wait(&mut p, "brew is asked", |_| f.asked() == 1);
        drop(p);
        let start = Instant::now();
        while f.stopped.load(AtOrd::SeqCst) == 0 {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn packages_nothing_is_read_again_by_itself_and_r_waits_for_the_answer() {
        let f = fake();
        let mut p = open(&f);
        let asked = f.asked();
        std::thread::sleep(Duration::from_millis(30));
        p.tick();
        assert_eq!(f.asked(), asked);
        f.hold.store(true, AtOrd::SeqCst);
        ch(&mut p, 'r');
        wait(&mut p, "asked", |_| f.asked() == asked + 1);
        ch(&mut p, 'r');
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(f.asked(), asked + 1);
        f.hold.store(false, AtOrd::SeqCst);
        read(&mut p);
    }

    #[test]
    fn packages_outside_text_never_reaches_the_terminal_raw() {
        let f = Fake::brew(&[("a\u{202e}b\u{1b}[2J", "1\u{2066}")], &[]);
        let mut p = open(&f);
        press(&mut p, KeyCode::Enter);
        let text = draw(&mut p, 80, 24);
        assert!(
            !text
                .chars()
                .any(|c| c == '\u{1b}' || c == '\u{202e}' || c == '\u{2066}'),
            "{text:?}"
        );
        let Outcome::Copy(name) = ch(&mut p, 'y') else {
            panic!("no copy")
        };
        assert!(
            !name.chars().any(|c| c.is_control() || c == '\u{202e}'),
            "{name:?}"
        );
    }

    #[test]
    fn packages_hint_names_the_keys_there_are() {
        with_lang(Lang::En, || {
            let long = hint(200, Some('\\'), false, true, false, false, None);
            for want in [
                "Esc close",
                "Enter details",
                "/ filter",
                "m manager",
                "r reload",
                "u upgrade",
                "d remove",
                "R index",
            ] {
                assert!(long.contains(want), "{long}");
            }
            assert!(!hint(200, None, false, false, false, false, None).contains("manager"));
            assert!(hint(200, None, true, false, false, false, None).contains("Esc up"));
            assert!(hint(12, None, false, false, false, false, None).width() <= 12);
        });
    }

    #[test]
    fn packages_a_name_no_command_takes_is_not_selected() {
        let f = Fake::brew(&[("-rf", "1")], &[]);
        let mut p = open(&f);
        assert!(matches!(ch(&mut p, ' '), Outcome::Notice(_)));
        assert_eq!(p.selected_count(), 0);
    }

    #[test]
    fn packages_notes_too_long_for_the_window_leave_the_list_and_say_so() {
        with_lang(Lang::En, || {
            let f = fake();
            let long = format!("Error: {}", "very long reason ".repeat(16));
            *f.outdated.lock().unwrap() = out(1, "", &long);
            let mut p = open(&f);
            let text = draw(&mut p, 50, 12);
            assert!(text.contains("more lines"), "{text}");
            assert!(text.contains("not all checked"), "{text}");
            assert!(text.contains("freetds"), "{text}");
        });
    }

    #[test]
    fn packages_of_winget_are_shown_and_copied_by_id() {
        with_lang(Lang::Ko, || {
            let mut p = open(&Fake::winget(&[&["가나 도구", "Made.Tool", "1.0", "1.1"]]));
            let text = draw(&mut p, 100, 24);
            assert!(row(&text, "가나 도구").contains("1.1"), "{text}");
            assert_eq!(ch(&mut p, 'y'), Outcome::Copy("Made.Tool".into()));
        });
    }

    const KERNELS: &str = "rpm\t0\t4\t1\tx86_64\trpm\n\
        kernel\t0\t6.1\t1\tx86_64\tkernel\nkernel\t0\t6.2\t1\tx86_64\tkernel\n";

    fn dnf(holds: &str) -> Arc<Fake> {
        let f = Fake::brew(&[], &[]);
        *f.managers.lock().unwrap() = Ok(vec![Manager::Dnf]);
        *f.rpm.lock().unwrap() = KERNELS.into();
        *f.holds.lock().unwrap() = holds.into();
        f
    }

    fn row<'a>(text: &'a str, name: &str) -> &'a str {
        text.lines().find(|l| l.contains(name)).unwrap()
    }

    #[test]
    fn packages_a_held_back_list_shows_unknown_not_blank() {
        with_lang(Lang::Ko, || {
            let mut p = open(&dnf("locked\n"));
            let text = draw(&mut p, 80, 24);
            assert!(row(&text, "kernel").contains(" ? "), "{text}");
            press(&mut p, KeyCode::Enter);
            let text = draw(&mut p, 80, 24);
            assert!(text.contains("새 버전: 알 수 없음"), "{text}");
        });
    }

    #[test]
    fn packages_the_selection_count_is_that_of_the_rows_marked() {
        with_lang(Lang::Ko, || {
            let mut p = open(&dnf(""));
            while p.current().is_some_and(|c| !c.id.starts_with("kernel")) {
                press(&mut p, KeyCode::Down);
            }
            ch(&mut p, ' ');
            assert_eq!(p.selected_count(), 2);
            let text = draw(&mut p, 80, 24);
            assert_eq!(text.lines().filter(|l| l.starts_with("│ * ")).count(), 2);
            assert!(title_text(&p, 200).contains("선택 2"), "{text}");
        });
    }

    #[test]
    fn packages_without_room_for_the_new_column_unknown_goes_to_the_mark() {
        let f = fake();
        *f.outdated.lock().unwrap() = out(1, "", "Error: offline");
        let mut p = open(&f);
        let text = draw(&mut p, 7, 90);
        let marked = text.lines().filter(|l| l.starts_with("│ ? ")).count();
        assert_eq!(marked, 4, "{text}");
        // where the column shows, the mark column is the selection's
        assert!(!draw(&mut p, 50, 24).contains("│ ? "));
    }

    #[test]
    fn packages_a_low_screen_keeps_the_not_checked_line() {
        with_lang(Lang::Ko, || {
            let f = fake();
            *f.outdated.lock().unwrap() = out(1, "", "Error: offline");
            let mut p = open(&f);
            for h in 4..12 {
                let text = draw(&mut p, 60, h);
                assert!(text.contains("새 버전을 다 확인하지 못함"), "{h}\n{text}");
            }
        });
    }

    #[test]
    fn packages_names_that_match_come_before_descriptions_that_do() {
        // every description is "the NAME package"
        let f = Fake::brew(
            &[
                ("ascii", "1"),
                ("zz-package", "1"),
                ("b-package", "1"),
                ("cc", "1"),
            ],
            &[("cc", "2")],
        );
        let mut p = open(&f);
        ch(&mut p, '/');
        for c in "package".chars() {
            ch(&mut p, c);
        }
        press(&mut p, KeyCode::Enter);
        assert_eq!(names(&p), ["b-package", "zz-package", "cc", "ascii"]);
        ch(&mut p, '=');
        assert_eq!(names(&p), ["zz-package", "b-package", "ascii", "cc"]);
    }

    struct Panics;

    impl Runner for Panics {
        fn run(
            &self,
            _a: &[String],
            _l: Duration,
            _c: &std::sync::atomic::AtomicBool,
        ) -> crate::session::CmdOutput {
            panic!("boom")
        }

        fn managers(
            &self,
            _c: &std::sync::atomic::AtomicBool,
        ) -> Result<Vec<Manager>, PackagesError> {
            Ok(vec![Manager::Brew])
        }
    }

    #[test]
    fn packages_a_worker_that_dies_is_said() {
        with_lang(Lang::Ko, || {
            let mut p = PackagesPane::open(Arc::new(Panics));
            read(&mut p);
            assert_eq!(p.error(), Some("수집이 중단됨"));
            assert!(draw(&mut p, 80, 24).contains("수집이 중단됨"));
        });
    }

    /// Every row of the buffer.
    #[test]
    fn packages_layout_row_by_row() {
        with_lang(Lang::Ko, || {
            let mut p = open(&fake());
            ch(&mut p, ' ');
            let head = [
                "┌ 패키지 · brew · 이 컴퓨터 · 4개 · 업데이트 2개 · 선택 1──────────────────────┐",
                "│   이름                          설치됨             새 버전            종류   │",
                "│ * freetds                       1.6.5              1.6.6              formula│",
                "│   zulu                          8.0.504            8.0.514            formula│",
                "│   ripgrep                       15.1.0                                formula│",
                "│   한글이름이아주긴패키지입니다… 1.0                                   formula│",
            ];
            let foot = [
                "│ f:전체 /:거르기 u:업그레이드 d:삭제 i:검색 U:전부 r:다시 읽기 Esc:닫기 \\:메뉴│",
                "└──────────────────────────────────────────────────────────────────────────────┘",
            ];
            assert_rows(&draw(&mut p, 80, 24), 80, 24, &head, &foot);
            let head = [
                "┌ 패키지 · brew · 이 컴퓨터 · 4개 · 업데이트 2개 · 선택 1──────────────────────────────────────────────────────────────┐",
                "│   이름                                             설치됨                       새 버전                       종류   │",
                "│ * freetds                                          1.6.5                        1.6.6                         formula│",
                "│   zulu                                             8.0.504                      8.0.514                       formula│",
                "│   ripgrep                                          15.1.0                                                     formula│",
                "│   한글이름이아주긴패키지입니다정말로               1.0                                                        formula│",
            ];
            let foot = [
                "│ Enter:자세히 f:전체 /:거르기 u:업그레이드 d:삭제 i:검색 U:전부 r:다시 읽기 R:색인 Space:선택 s:정렬 Esc:닫기 \\:메뉴  │",
                "└──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘",
            ];
            assert_rows(&draw(&mut p, 120, 40), 120, 40, &head, &foot);
            let head = [
                "┌ 패키지 · brew · 이 컴퓨터 · 4개 · 업데이트 2개…┐",
                "│   이름             설치됨    새 버전    종류   │",
                "│ * freetds          1.6.5     1.6.6      formula│",
                "│   zulu             8.0.504   8.0.514    formula│",
                "│   ripgrep          15.1.0               formula│",
                "│   한글이름이아주…  1.0                  formula│",
            ];
            let foot = [
                "│ /:거르기 u:업그레이드 i:검색 Esc:닫기 \\:메뉴   │",
                "└────────────────────────────────────────────────┘",
            ];
            assert_rows(&draw(&mut p, 50, 20), 50, 20, &head, &foot);
        });
    }

    /// The text is `head`, rows empty inside the box, then `foot`.
    fn assert_rows(text: &str, w: usize, h: usize, head: &[&str], foot: &[&str]) {
        let blank = format!("│{}│", " ".repeat(w - 2));
        let empty = std::iter::repeat_n(blank.as_str(), h - head.len() - foot.len());
        let want: Vec<&str> = head
            .iter()
            .copied()
            .chain(empty)
            .chain(foot.iter().copied())
            .collect();
        assert_eq!(text.lines().collect::<Vec<_>>(), want, "{w}x{h}\n{text}");
    }

    /// ripgrep and zulu were asked for; freetds (with an update) and the long
    /// one came with another.
    fn pulled_in() -> Arc<Fake> {
        let fake = fake();
        let formula = |n: &str, asked: bool| {
            serde_json::json!({"name": n, "full_name": n, "linked_keg": "1",
                "installed": [{"version": "1", "installed_on_request": asked}]})
        };
        let all = [
            formula("ripgrep", true),
            formula("freetds", false),
            formula("zulu", true),
            formula("libpulled", false),
        ];
        *fake.installed.lock().unwrap() = out(
            0,
            &serde_json::json!({"formulae": all, "casks": []}).to_string(),
            "",
        );
        fake
    }

    #[test]
    fn at_first_only_what_was_asked_for_is_listed() {
        with_lang(Lang::Ko, || {
            let mut p = open(&pulled_in());
            assert_eq!(names(&p), ["zulu", "ripgrep"]);
            let title = title_text(&p, 200);
            assert!(title.contains("2개 · 의존성 2개 숨김 (a)"), "{title}");
            // the updates are of all, the hidden ones too
            assert!(title.contains("업데이트 2개"), "{title}");
            ch(&mut p, 'a');
            assert_eq!(names(&p), ["freetds", "zulu", "libpulled", "ripgrep"]);
            let title = title_text(&p, 200);
            assert!(title.contains("4개") && !title.contains("숨김"), "{title}");
            ch(&mut p, 'a');
            assert_eq!(names(&p), ["zulu", "ripgrep"]);
            assert!(draw(&mut p, 100, 20).contains("숨김 (a)"));
        });
    }

    #[test]
    fn a_filter_that_only_a_hidden_one_matches_says_how_to_see_it() {
        with_lang(Lang::Ko, || {
            let mut p = open(&pulled_in());
            ch(&mut p, '/');
            for c in "libp".chars() {
                ch(&mut p, c);
            }
            assert!(names(&p).is_empty());
            let text = draw(&mut p, 100, 20);
            assert!(text.contains("a 의존성까지 보기"), "{text}");
            press(&mut p, KeyCode::Enter);
            ch(&mut p, 'a');
            assert_eq!(names(&p), ["libpulled"]);
        });
    }

    /// The other panel's place of an 80-column screen is 38 columns inside.
    #[test]
    fn the_audit_is_readable_in_38_columns() {
        let finding = |id: &str, severity: &str| {
            format!(r#"{{"id":"{id}","severity":"{severity}","summary":"a long summary"}}"#)
        };
        let found = [finding("CVE-1", "CRITICAL"), finding("CVE-2", "LOW")].join(",");
        let json = format!(
            r#"{{"checked":4,"complete":true,"findings":[{{"formula":"imagemagick","version":"7.1.2","vulnerabilities":[{found}]}}]}}"#
        );
        for (lang, asks, header, affected) in [
            (Lang::Ko, "y: OSV.dev에 보내기", "이름", "1개에 있음"),
            (Lang::En, "y: send to OSV.dev", "Name", "1 affected"),
        ] {
            with_lang(lang, || {
                let f = fake();
                *f.vulns.lock().unwrap() = out(1, &json, "");
                let mut p = open(&f);
                ch(&mut p, 'A');
                let question = draw(&mut p, 40, 20);
                assert!(question.contains("OSV.dev"), "{question}");
                assert!(question.contains(asks), "{question}");
                ch(&mut p, 'y');
                wait(&mut p, "the audit", |p| !p.searching());
                let text = draw(&mut p, 40, 20);
                assert!(text.lines().next().unwrap().contains(affected), "{text}");
                let head = text.lines().find(|l| l.contains(header)).unwrap();
                assert!(!head.contains("Kind") && !head.contains("종류"), "{text}");
                let row = text
                    .lines()
                    .find(|l| l.contains("imagemagick"))
                    .expect(&text);
                assert!(row.contains("CRITICAL"), "{text}");
                assert!(text.contains("Esc"), "{text}");
            });
        }
        // where there is room it is as it was
        with_lang(Lang::Ko, || {
            let f = fake();
            *f.vulns.lock().unwrap() = out(1, &json, "");
            let mut p = open(&f);
            ch(&mut p, 'A');
            ch(&mut p, 'y');
            wait(&mut p, "the audit", |p| !p.searching());
            let text = draw(&mut p, 100, 20);
            assert!(text.contains("취약점 · brew"), "{text}");
            assert!(text.contains("7.1.2") && text.contains("종류"), "{text}");
        });
    }

    /// The text of the box, its lines joined.
    fn said(text: &str) -> String {
        let words = text.replace(['│', '\n'], " ");
        words.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn the_question_about_sending_is_whole_in_a_small_window() {
        for (lang, parts) in [
            (
                Lang::Ko,
                [
                    "OSV.dev",
                    "이름과 버전",
                    "기억",
                    "서버",
                    "y 보내기",
                    "y: OSV.dev에 보내기",
                ],
            ),
            (
                Lang::En,
                [
                    "OSV.dev",
                    "names and versions",
                    "remembered",
                    "server",
                    "y sends",
                    "y: send to OSV.dev",
                ],
            ),
        ] {
            with_lang(lang, || {
                for (w, h) in [(40, 8), (40, 20), (100, 12)] {
                    let mut p = open(&fake());
                    ch(&mut p, 'A');
                    let text = draw(&mut p, w, h);
                    let all = said(&text);
                    for part in parts {
                        assert!(all.contains(part), "{w}x{h} {part}: {text}");
                    }
                    assert!(!all.contains("y:이름") && !all.contains("y:copy"), "{text}");
                }
            });
        }
    }

    #[test]
    fn a_check_of_nothing_is_not_said_to_affect_none() {
        with_lang(Lang::Ko, || {
            let f = fake();
            *f.vulns.lock().unwrap() = out(0, r#"{"findings":[],"checked":0,"complete":true}"#, "");
            let mut p = open(&f);
            ch(&mut p, 'A');
            ch(&mut p, 'y');
            wait(&mut p, "the audit", |p| !p.searching());
            let text = draw(&mut p, 100, 20);
            assert!(!text.contains("0개에 있음"), "{text}");
            assert!(text.contains("다 검사하지 못함"), "{text}");
        });
    }

    #[test]
    fn a_yes_taken_back_on_disk_is_asked_again_after_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("osv-send");
        std::fs::write(&kept, "").unwrap();
        let mut p = PackagesPane::open_keeping(fake(), &Arc::default(), Some(kept.clone()));
        read(&mut p);
        std::fs::remove_file(&kept).unwrap();
        ch(&mut p, 'r');
        read(&mut p);
        ch(&mut p, 'A');
        assert!(p.asks_to_send());
    }

    fn npm() -> Arc<Fake> {
        let installed = [("semver", "7.0.0"), ("@corp/tool", "1.0.0")];
        let fake = Fake::npm(&installed, &[("semver", "7.8.6")]);
        fake.npm_says(" config get @", out(0, "http://key@npm.corp/\n", ""));
        fake
    }

    #[test]
    fn a_reason_takes_no_control_characters_from_a_package_name() {
        with_lang(Lang::Ko, || {
            let f = Fake::brew(&[("wget", "1.0")], &[]);
            let mut p = open(&f);
            p.rows[0].id = "wg\u{1b}[31m\net".into();
            let got = p.why_not(Cmd::Letter('u')).expect("nothing newer");
            assert!(got.starts_with("새 버전이 없음: wg"), "{got:?}");
            assert!(!got.chars().any(char::is_control), "{got:?}");
        });
    }

    #[test]
    fn uv_changes_what_is_chosen_and_nothing_in_the_offline_mode() {
        with_lang(Lang::Ko, || {
            let f = Fake::py(Manager::Uv, "black v24.2.0\n- black\nruff v0.3.0\n- ruff\n");
            let mut p = PackagesPane::open_set(f.clone(), &Arc::default(), None, false);
            read(&mut p);
            for key in ['R', 'U'] {
                ch(&mut p, key);
                assert!(!p.checking() && !p.searching(), "{key}");
                assert!(draw(&mut p, 120, 20).contains("고른 뒤 u"), "{key}");
            }
            ch(&mut p, 'u');
            wait(&mut p, "the question", |p| !p.checking());
            let ask = p.take_ask().unwrap();
            assert_eq!(ask.steps.commands, [["uv", "tool", "upgrade", "black"]]);
            // whom it asks is not known
            assert_eq!(ask.from, [None]);
            p.set_offline(true);
            ch(&mut p, 'u');
            wait(&mut p, "the refusal", |p| !p.checking());
            assert!(p.take_ask().is_none());
            assert!(draw(&mut p, 120, 20).contains("offline_mode"));
            // to remove fetches nothing
            ch(&mut p, 'd');
            wait(&mut p, "the question", |p| !p.checking());
            assert!(p.take_ask().is_some());
            // nor does the "search", which is the name that was typed
            p.search("tox".into());
            wait(&mut p, "the name", |p| !p.searching());
            assert_eq!(p.shown()[0].id, "tox");
            ch(&mut p, 'I');
            wait(&mut p, "the refusal", |p| !p.checking());
            assert!(p.take_ask().is_none());
            assert!(draw(&mut p, 120, 20).contains("offline_mode"));
        });
    }

    /// Before 1.5 pipx may fetch a pip for itself, whatever it is run for.
    #[test]
    fn an_old_pipx_is_not_run_in_the_offline_mode() {
        with_lang(Lang::Ko, || {
            const LIST: &str = r#"{"venvs": {"black": {"metadata": {"main_package":
{"package_or_url": "black", "package_version": "24.2.0"}}}}}"#;
            let f = Fake::py(Manager::Pipx, LIST);
            f.npm_says("pipx --version", out(0, "1.4.3\n", ""));
            let mut p = PackagesPane::open_set(f.clone(), &Arc::default(), None, true);
            read(&mut p);
            assert!(draw(&mut p, 120, 20).contains("offline_mode"));
            p.search("tox".into());
            wait(&mut p, "the refusal", |p| !p.searching());
            assert_eq!(
                f.asked.lock().unwrap().join("|").matches(" list ").count(),
                0
            );
            // turned on over an open list
            let mut p = PackagesPane::open_set(f.clone(), &Arc::default(), None, false);
            read(&mut p);
            p.set_offline(true);
            ch(&mut p, 'd');
            wait(&mut p, "the refusal", |p| !p.checking());
            assert!(p.take_ask().is_none());
            // it is not blamed for what else went wrong
            f.npm_says("pipx --version", out(1, "", "ssh: gone"));
            ch(&mut p, 'd');
            wait(&mut p, "the refusal", |p| !p.checking());
            let text = draw(&mut p, 120, 20);
            assert!(
                text.contains("ssh: gone") && !text.contains("offline_mode"),
                "{text}"
            );
            f.npm_says("pipx --version", out(0, "1.5.0\n", ""));
            ch(&mut p, 'd');
            wait(&mut p, "the question", |p| !p.checking());
            assert!(p.take_ask().is_some_and(|a| a.from.is_empty()));
            // in the results `R` and `U` say the way back
            p.set_offline(false);
            p.search("tox".into());
            wait(&mut p, "the name", |p| !p.searching());
            for key in ['R', 'U'] {
                ch(&mut p, key);
                assert!(draw(&mut p, 120, 20).contains("Esc로 목록에"), "{key}");
            }
        });
    }

    /// Turned on while it reads or looks something up.
    #[test]
    fn an_old_pipx_that_runs_is_stopped_by_the_offline_mode() {
        with_lang(Lang::Ko, || {
            let f = Fake::py(Manager::Pipx, r#"{"venvs": {}}"#);
            f.npm_says("pipx --version", out(0, "1.4.3\n", ""));
            let lists = |f: &Fake| {
                let asked = f.asked.lock().unwrap();
                asked.iter().filter(|l| l.contains(" list ")).count()
            };
            let mut p = PackagesPane::open_set(f.clone(), &Arc::default(), None, false);
            read(&mut p);
            for search in [true, false] {
                p.set_offline(false);
                f.hold.store(true, AtOrd::SeqCst);
                let before = lists(&f);
                if search {
                    p.search("tox".into());
                } else {
                    ch(&mut p, 'r');
                }
                wait(&mut p, "the list is asked", |_| lists(&f) > before);
                p.set_offline(true);
                assert!(!p.searching(), "{search}");
                // (it is still held: only being stopped ends it)
                wait(&mut p, "it is stopped", |p| {
                    let stopped = f.stopped.load(AtOrd::SeqCst);
                    !p.loading() && stopped == if search { 1 } else { 2 }
                });
                assert_eq!(lists(&f), before + 1, "it is not asked again");
                f.hold.store(false, AtOrd::SeqCst);
                assert!(draw(&mut p, 120, 20).contains("offline_mode"), "{search}");
            }
        });
    }

    /// The smallest screen: what is not checked is said, and no key is
    /// offered that does nothing.
    #[test]
    fn uv_fits_a_small_screen() {
        with_lang(Lang::Ko, || {
            let f = Fake::py(Manager::Uv, "black v24.2.0\n- black\n");
            let mut p = PackagesPane::open_set(f, &Arc::default(), None, false);
            read(&mut p);
            let text = draw(&mut p, 40, 18);
            assert!(text.contains("black") && text.contains("24.2.0"), "{text}");
            assert!(text.contains("확인하지 않음"), "{text}");
            let keys = hint(200, None, false, false, false, false, Some(Manager::Uv));
            assert!(
                keys.contains("업그레이드") && !keys.contains("전부"),
                "{keys}"
            );
            assert!(!keys.contains("색인") && !keys.contains("취약점"), "{keys}");
        });
    }

    fn npm_asked(f: &Fake) -> Vec<String> {
        let asked = f.asked.lock().unwrap();
        let sends = asked.iter().filter(|l| l.contains(" outdated "));
        sends.cloned().collect()
    }

    fn newer_of(p: &PackagesPane) -> Vec<&str> {
        let newer = p.rows.iter().filter(|r| r.available.is_some());
        newer.map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn npm_s_registries_are_told_the_names_only_after_a_yes_that_is_kept() {
        with_lang(Lang::Ko, || {
            let dir = tempfile::tempdir().unwrap();
            let kept = dir.path().join("osv-send");
            let open_it = |f: &Arc<Fake>| {
                PackagesPane::open_keeping(f.clone(), &Arc::default(), Some(kept.clone()))
            };
            let f = npm();
            let mut p = open_it(&f);
            read(&mut p);
            let text = draw(&mut p, 120, 20);
            assert!(text.contains("R (npm 저장소에 물음)"), "{text}");
            assert!(text.contains("업데이트 확인 안 됨"), "{text}");
            assert!(text.contains("/npm/lib/node_modules"), "{text}");
            // an update of all is not known to be nothing
            ch(&mut p, 'U');
            assert!(draw(&mut p, 120, 20).contains("R로 먼저 확인"));
            ch(&mut p, 'R');
            assert!(p.asks_to_send());
            let text = draw(&mut p, 120, 20);
            assert!(text.contains("npm.corp, registry.npmjs.org"), "{text}");
            assert!(!text.contains("key"), "{text}");
            // any other key is a no
            ch(&mut p, 'R');
            assert!(!p.asks_to_send() && !p.searching());
            assert!(npm_asked(&f).is_empty());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

            ch(&mut p, 'R');
            ch(&mut p, 'y');
            assert!(p.looks_for_newer());
            wait(&mut p, "the newer ones", |p| !p.searching());
            assert_eq!(npm_asked(&f).len(), 2);
            assert_eq!(newer_of(&p), ["semver"]);
            assert!(p.checked);
            // a file for each registry, naming none
            let names: Vec<_> = (std::fs::read_dir(dir.path()).unwrap())
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(names.len(), 2);
            assert!(
                names.iter().all(|n| n.starts_with("npm-send-")),
                "{names:?}"
            );
            // not asked again: here, nor in the next window, which checks by
            // itself
            ch(&mut p, 'R');
            assert!(!p.asks_to_send() && p.looks_for_newer());
            wait(&mut p, "the newer ones", |p| !p.searching());
            let mut p = open_it(&f);
            read(&mut p);
            wait(&mut p, "the newer ones", |p| !p.searching());
            assert_eq!(npm_asked(&f).len(), 6);
            assert_eq!(newer_of(&p), ["semver"]);

            // a server's npm is another matter
            let mut other = Arc::into_inner(npm()).unwrap();
            other.host = Some("web1".into());
            let other = Arc::new(other);
            let mut p = open_it(&other);
            read(&mut p);
            assert!(!p.looks_for_newer());
            ch(&mut p, 'R');
            assert!(p.asks_to_send());

            // taken back on the disk
            for name in names {
                std::fs::remove_file(dir.path().join(name)).unwrap();
            }
            let mut p = open_it(&f);
            read(&mut p);
            assert!(!p.looks_for_newer());
        });
    }

    #[test]
    fn a_check_of_npm_that_is_stopped_leaves_the_list() {
        let f = npm();
        let mut p = open(&f);
        ch(&mut p, 'R');
        ch(&mut p, 'y');
        assert!(p.looks_for_newer());
        // nothing else starts over it
        ch(&mut p, 'u');
        assert!(p.working.is_none());
        p.act(Action::Cancel);
        assert!(!p.searching());
        assert_eq!(p.shown().len(), 2);
        assert!(!p.checked);
    }

    #[test]
    fn the_offline_mode_keeps_npm_from_public_registries_alone() {
        with_lang(Lang::Ko, || {
            let f = npm();
            let mut p = PackagesPane::open_set(f.clone(), &Arc::default(), None, true);
            read(&mut p);
            // the own one may be asked
            ch(&mut p, 'R');
            let text = draw(&mut p, 120, 20);
            assert!(text.contains("npm.corp:"), "{text}");
            assert!(!text.contains("registry.npmjs.org"), "{text}");
            ch(&mut p, 'y');
            wait(&mut p, "the newer ones", |p| !p.searching());
            let asked = npm_asked(&f);
            assert_eq!(asked.len(), 1);
            assert!(asked[0].ends_with(" @corp/tool"), "{asked:?}");

            let refused = |p: &mut PackagesPane| {
                let text = draw(p, 120, 20);
                assert!(text.contains("offline_mode"), "{text}");
                assert!(!p.checking() && !p.searching() && !p.has_ask());
            };
            // the search is the common registry's
            p.search("semver".into());
            refused(&mut p);
            p.hush();
            let at = p.shown().iter().position(|r| r.id == "semver").unwrap();
            p.cursor = at;
            ch(&mut p, 'u');
            wait(&mut p, "the refusal", |p| !p.checking());
            refused(&mut p);
            // set to the public one since the list was read
            f.npm_says(" get registry", out(0, "http://npm.corp/\n", ""));
            let mut own = PackagesPane::open_set(f.clone(), &Arc::default(), None, true);
            read(&mut own);
            f.npm_says(" get registry", out(0, "https://registry.npmjs.org/\n", ""));
            own.search("semver".into());
            wait(&mut own, "the refusal", |p| !p.searching());
            assert!(draw(&mut own, 120, 20).contains("offline_mode"));
            let asked = f.asked.lock().unwrap().join("|");
            assert!(!asked.contains(" search "), "{asked}");
            // to remove fetches nothing
            ch(&mut p, 'd');
            assert!(p.checking());
            p.forget_ask();

            // all of it at a public one
            let f = Fake::npm(&[("semver", "7.0.0")], &[]);
            let mut p = PackagesPane::open_set(f.clone(), &Arc::default(), None, true);
            read(&mut p);
            ch(&mut p, 'R');
            assert!(!p.asks_to_send());
            refused(&mut p);
            assert!(npm_asked(&f).is_empty());
        });
    }

    #[test]
    fn the_offline_mode_ends_a_check_of_a_public_registry() {
        let f = Fake::npm(&[("semver", "7.0.0")], &[]);
        let mut p = open(&f);
        ch(&mut p, 'R');
        assert!(p.asks_to_send());
        p.set_offline(true);
        assert!(!p.asks_to_send());
        p.set_offline(false);
        ch(&mut p, 'R');
        ch(&mut p, 'y');
        assert!(p.looks_for_newer());
        p.set_offline(true);
        assert!(!p.searching());
        // one of the own network goes on
        let f = Fake::npm(&[("semver", "7.0.0")], &[]);
        f.npm_says(" get registry", out(0, "http://npm.corp/", ""));
        let mut p = open(&f);
        ch(&mut p, 'R');
        ch(&mut p, 'y');
        p.set_offline(true);
        assert!(p.looks_for_newer());
    }

    /// Half of an 80 column screen: all of it must be there, or `y` is no yes.
    #[test]
    fn the_question_about_npm_is_whole_in_a_narrow_window() {
        for (lang, end) in [(Lang::Ko, "다른 키 취소"), (Lang::En, "else cancels")] {
            with_lang(lang, || {
                let f = Fake::npm(&[("semver", "7.0.0")], &[]);
                let mut p = open(&f);
                ch(&mut p, 'R');
                let text = draw(&mut p, 40, 18);
                let words = text.replace(['│', '\n'], " ");
                let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
                assert!(words.contains("registry.npmjs.org"), "{text}");
                assert!(words.contains(end), "{text}");
                // cut off
                let text = draw(&mut p, 40, 6);
                assert!(!text.contains("registry.npmjs.org"), "{text}");
                press(&mut p, KeyCode::Char('y'));
                assert!(!p.asks_to_send() && !p.searching());
                // nor before it was drawn, though the last one was
                ch(&mut p, 'R');
                draw(&mut p, 40, 18);
                press(&mut p, KeyCode::Char('n'));
                ch(&mut p, 'R');
                press(&mut p, KeyCode::Char('y'));
                assert!(!p.asks_to_send() && !p.searching());
                assert!(npm_asked(&f).is_empty());
            });
        }
    }

    /// A no to a new registry is none to one that was agreed to.
    #[test]
    fn a_no_to_one_registry_leaves_the_other() {
        let f = npm();
        let mut p = open(&f);
        p.agreed.insert("npm.corp".into());
        ch(&mut p, 'R');
        assert!(p.asks_to_send());
        ch(&mut p, 'n');
        wait(&mut p, "the newer ones", |p| !p.searching());
        let asked = npm_asked(&f);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].ends_with(" @corp/tool"), "{asked:?}");
    }
}
