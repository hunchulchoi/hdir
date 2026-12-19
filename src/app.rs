//! Application state and key handling (no terminal IO).

use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use crate::assoc::{self, AssocRule, DefaultAction, RunMode};
use crate::cmdline::{self, CdTarget, CmdEvent, CmdLine, History, LocationCmd};
use crate::config::{self, Mode, Settings};
use crate::dialog::{self, Dialog, DialogResult};
use crate::editor::{self, EditResult, EditorRunner};
use crate::fs_ops::{self};
use crate::fs_ops::{OpOutcome, OpReport};
use crate::job::{
    ConflictAnswer, ExtractSpec, JobEvent, JobHandle, JobKind, JobSpec, ProgressView,
};
use crate::keymap::{Action, Context};
use crate::launcher::{self, SharedLauncher};
use crate::loader::Loader;
use crate::menu::{self, Menu, MenuEvent};
use crate::panel::{AsyncEnter, EntryKind, LoadKind, LoadRequest, Panel};

use crate::preview::{self, Preview};
use crate::remote::{self, SshTarget};
use crate::remote_ops::{self, EditCopy};
use crate::screen::{self, TextScreen};
use crate::servers::{self, Server, SshHost};
use crate::session::{self, Cmd, Established, RemoteSession, SystemCmd, disconnected_msg};
use crate::tasks::{self, JobId, SrcKind};
use crate::theme::{self, Theme};
use crate::transfer;
use crate::trash::{
    self, PurgeReport, RestoreResult, TrackedDelete, TrashBackend, TrashEntry, TrashView,
};
use crate::ui::{self, PreviewBody, PreviewView, View};
use crate::undo::{UndoApplied, UndoOp, UndoStack};
use crate::vfs::Location;
use crate::viewer::{self, Viewer};

pub use crate::ui::panel_rows;

/// Reverses one op off the UI thread.
pub type UndoRunner = Arc<dyn Fn(UndoOp) -> UndoApplied + Send + Sync>;

/// What a currently open dialog will do once answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingAction {
    /// A message to read; Enter or Esc closes it.
    Notice,
    Mkdir {
        at: PanelsAt,
    },
    /// `+` / `-`: the pattern of the files to select / unselect.
    SelectPattern {
        select: bool,
    },
    /// Alt+F7, first question: the name pattern.
    FindName,
    /// Alt+F7, second question: the text to find (may be empty).
    FindText {
        pattern: String,
    },
    Rename {
        from: PathBuf,
        at: PanelsAt,
    },
    Trash {
        paths: Vec<PathBuf>,
    },
    /// A delete confirmed while a finished job that did not end cleanly on
    /// the same paths is still listed: asked once more, naming that job.
    TrashAfterProblem {
        paths: Vec<PathBuf>,
    },
    /// The same for a permanent delete on a server.
    RemoteDeleteAfterProblem {
        panel: usize,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        names: Vec<OsString>,
    },
    /// Folder compare, Apply: the copies, confirmed once before they start.
    DirApply {
        left: PathBuf,
        right: PathBuf,
        batches: Vec<crate::dircmp::Batch>,
    },
    /// Permanent delete on a remote host (no trash there).
    RemoteDelete {
        panel: usize,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        names: Vec<OsString>,
    },
    /// Destination prompt for F5 (copy) / F6 (move).
    Transfer {
        kind: JobKind,
        sources: Vec<PathBuf>,
        /// The panels when it opened: a connect or a load may change them
        /// before Enter, and the names belong to what was shown then.
        at: PanelsAt,
    },
    /// Quit while jobs run or wait.
    QuitJobs {
        cd: bool,
    },
    /// Answer to a worker's overwrite question.
    Conflict,
    /// The extraction job asks "it is big, go on?".
    ExtractLarge,
    TrashPurge {
        panel: usize,
        entries: Vec<TrashEntry>,
    },
    /// Favorites list: the label of the folder or pair `target` (empty
    /// clears it).
    FavoriteLabel {
        target: crate::places::HotEntry,
        /// The list row to come back to.
        row: usize,
    },
    /// Favorites list: add the folder `path` under the typed label.
    FavoriteAdd {
        path: PathBuf,
        row: usize,
    },
    /// Favorites list: add the left + right pair under the typed label.
    FavoritePairAdd {
        left: PathBuf,
        right: PathBuf,
        row: usize,
    },
}

/// What a connect worker should establish.
#[derive(Clone)]
enum ConnectKind {
    New {
        server: Server,
        path: Option<String>,
    },
    Reconnect(Arc<RemoteSession>),
}

/// One connect attempt for a panel; `attempt` identifies the latest attempt.
#[derive(Clone)]
struct ConnectJob {
    idx: usize,
    attempt: u64,
    kind: ConnectKind,
    target: SshTarget,
}

enum ConnectDone {
    Established(Established),
    Revived,
}

enum ConnectMsg {
    /// The master is not running: ssh must run on the real terminal.
    NeedAuth(ConnectJob),
    Done {
        idx: usize,
        attempt: u64,
        result: Result<ConnectDone, String>,
    },
}

/// What an open F9 menu is choosing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuKind {
    Main,
    /// Row 0 adds the current folder; row `i` is `self.favorites` entry
    /// `i - 1` (separators included).
    Favorites,
    /// Visited folders, newest first.
    History(Vec<PathBuf>),
    /// Theme names, parallel to the menu items.
    Theme(Vec<String>),
    /// Open-with choices for `path`, parallel to the menu items.
    OpenWith {
        path: PathBuf,
        choices: Vec<OpenChoice>,
        /// Set when `path` is on a remote host.
        session: Option<Arc<RemoteSession>>,
    },
    /// How the active panel is sorted: [`crate::panel::SortKey::ALL`].
    Sort,
    /// Alt+F1/F2 location picker for `panel`: item 0 is local, then the
    /// drive roots (Windows), then `servers`.
    Location {
        panel: usize,
        drives: Vec<PathBuf>,
        servers: Vec<Server>,
    },
}

/// One entry of the open-with menu.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OpenChoice {
    Rule(AssocRule),
    System,
    Viewer,
}

/// A tree listing from a worker: (tree generation, folder, its subfolders).
type TreeListing = (u64, PathBuf, Result<Vec<crate::tree::Sub>, String>);

pub type TreeReader =
    Arc<dyn Fn(&Path, bool) -> Result<Vec<crate::tree::Sub>, String> + Send + Sync>;

/// The device a tree folder is on (an expand-all stays on one device).
pub type TreeDevice = Arc<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// What an expand-all worker sends: (tree generation, walk id, the news).
type WalkEvent = (u64, u64, WalkMsg);

enum WalkMsg {
    /// Folders read, in the order they were read.
    Batch(Vec<crate::tree::Listing>),
    /// The walk ended.
    Done(crate::tree::WalkSummary),
}

/// The running expand-all (`*`) of the open tree.
struct TreeWalk {
    id: u64,
    generation: u64,
    root: PathBuf,
    cancel: Arc<AtomicBool>,
    rx: Receiver<WalkEvent>,
    /// Folders applied to the tree so far.
    folders: usize,
}

/// What a whole-disk search worker sends.
type FindEvent = (u64, u64, FindMsg);

enum FindMsg {
    Batch(crate::tree::FindBatch),
    Done(crate::tree::FindSummary),
}

/// The running (or finished) whole-disk search of the open tree.
struct TreeFind {
    id: u64,
    generation: u64,
    cancel: Arc<AtomicBool>,
    rx: Receiver<FindEvent>,
    /// What the worker counts as it goes; read each tick.
    counts: Arc<crate::tree::FindCounts>,
    scanned: usize,
    errors: usize,
    done: bool,
    capped: bool,
    /// The worker died before it finished.
    failed: bool,
}

/// Counts a walker thread while it lives (even after it was abandoned).
struct WalkerGuard(Arc<std::sync::atomic::AtomicUsize>);

impl Drop for WalkerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A local folder chosen for a remote panel, and where the panel was then:
/// once it has moved on, the choice is void.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PlaceChoice {
    panel: usize,
    /// Connection generation.
    generation: u64,
    /// The folder it showed, and the one it was loading.
    from: (PathBuf, Option<PathBuf>),
    dir: PathBuf,
}

/// A hotlist pair chosen and waiting for its folders to be checked.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PairChoice {
    id: u64,
    left: PathBuf,
    right: PathBuf,
    /// The connection generation when it was chosen.
    generation: u64,
    /// Where each panel was then; the choice is void once one has moved on.
    from: [PanelSpot; 2],
    /// Its check has been started (it waits while too many are running).
    asked: bool,
}

/// Where a panel was when a pair was chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PanelSpot {
    cwd: PathBuf,
    loading: Option<PathBuf>,
    remote: bool,
    archive: bool,
}

/// Sends a failure answer when dropped before the real one was sent.
struct PairGuard {
    tx: Sender<PairAnswer>,
    id: u64,
    sent: bool,
}

impl Drop for PairGuard {
    fn drop(&mut self) {
        if !self.sent {
            let _ = self.tx.send((self.id, false, false));
        }
    }
}

/// A worker's verdict on the two folders of the pair request `id`.
type PairAnswer = (u64, bool, bool);

/// Why a pair cannot be saved or used right now.
fn pair_unsupported() -> String {
    crate::i18n::t(
        "원격·압축 파일·휴지통 패널의 좌우 폴더 쌍은 아직 지원하지 않음",
        "Pairs of left+right folders are not supported yet for remote, archive or trash panels",
    )
    .into()
}

/// How wide one side of a pair may be in the list.
const PAIR_SIDE_WIDTH: usize = 28;

/// `s` with control characters turned into spaces.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// `left ⇄ right` for the F11 list: one line, each side cut at the front so
/// that the ends (the folder names) stay visible.
fn pair_text(left: &Path, right: &Path) -> String {
    let side = |p: &Path| ui::tail_width(&one_line(&ui::tilde_path(p)), PAIR_SIDE_WIDTH);
    format!("{} ⇄ {}", side(left), side(right))
}

/// Status while a choice waits for its check to start.
fn place_wait_msg() -> &'static str {
    crate::i18n::t(
        "앞서 고른 폴더가 응답하지 않아 기다리는 중",
        "Waiting: the folders chosen before do not answer",
    )
}

/// Whether a folder can be listed; a test can replace it.
pub type PlaceCheck = Arc<dyn Fn(&Path) -> bool + Send + Sync>;

/// Folders chosen for a remote panel checked at once; after that only the
/// latest choice waits (a dead mount never piles up threads).
const PLACE_CHECKS: usize = 4;

/// Tree folders read at once; the rest wait (a slow mount never piles up
/// threads).
const TREE_READERS: usize = 4;
/// Expand-all, whole-disk-search and file-search (Alt+F7) workers alive at
/// once, abandoned ones (stuck in a read of a dead mount) included: further
/// `*` is refused, and a file search waits, until one is gone.
const TREE_WALKERS: usize = 2;
/// Folders of an expand-all applied per tick (the UI never gets a flood).
/// Counted in folders: a walker may send one folder per batch.
const TREE_WALK_FOLDERS: usize = 512;
/// Messages of an expand-all waiting for the UI: each is a batch of one to
/// `WALK_BATCH` listings. The worker blocks when they pile up (and is freed
/// when the receiver is dropped); what they hold stays bounded by the cap on
/// listed subfolders.
const TREE_WALK_QUEUE: usize = 1024;
/// Batches of a whole-disk search applied per tick.
const TREE_FIND_BATCHES: usize = 32;
/// Batches of a whole-disk search waiting for the UI; the worker blocks
/// when they pile up.
const TREE_FIND_QUEUE: usize = 64;
/// How many recent folders the directory tree lists above it.
const TREE_RECENT: usize = 10;

/// The open popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMenu {
    pub menu: Menu,
    kind: MenuKind,
}

/// Main menu entries (label prefixes are matched by tests).
const MENU_THEME: usize = 0;
const MENU_HIDDEN: usize = 1;
const MENU_KEYS: usize = 2;
const MENU_RELOAD: usize = 3;
const MENU_WARNINGS: usize = 4;
const MENU_OPEN_WITH: usize = 5;
const MENU_FAVORITES: usize = 6;
const MENU_HISTORY: usize = 7;
const MENU_TREE: usize = 8;
const MENU_SORT: usize = 9;
const MENU_FIND: usize = 10;
const MENU_RENAME: usize = 11;
const MENU_COMPARE: usize = 12;
const MENU_DIRCMP: usize = 13;
const MENU_QUICK: usize = 14;
const MENU_COLUMNS: usize = 15;
const MENU_JOBS: usize = 16;

/// Decides off the UI thread whether a file is text (first chunk only).
pub type TextProbe = Arc<dyn Fn(&Path) -> Result<bool, String> + Send + Sync>;

/// Reads the first 8 KiB of `path` and classifies it like the preview does.
/// Errors (vanished, unreadable, dangling symlink, special file) carry the
/// user-facing reason; special files are refused before any blocking open.
pub fn probe_text(path: &Path) -> Result<bool, String> {
    use std::io::Read;
    // `metadata` follows symlinks, so a link to a FIFO is refused as well.
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() {
        return Err(remote_ops::special_file().into());
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Second guard: never block in open() if the file turns into a FIFO.
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path).map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    file.take(8 * 1024)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    Ok(matches!(
        preview::classify(&buf, meta.len()),
        Preview::Text { .. } | Preview::Empty
    ))
}

/// An association run waiting for the main loop to suspend the TUI.
struct RunJob {
    plan: assoc::Plan,
    cwd: PathBuf,
    mode: RunMode,
    panel: usize,
    name: OsString,
    /// What the user configured, for error messages.
    label: String,
    /// Downloaded copy of a remote file; removed when the run is over.
    temp: Option<tempfile::TempDir>,
}

/// What to do with a remote file once it is downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FetchPurpose {
    Edit,
    Rule(AssocRule),
    System,
}

/// An F4 edit of a remote file: the downloaded copy waits here while the
/// editor runs, then decides whether to upload.
struct RemoteEditCtx {
    session: Arc<RemoteSession>,
    remote: PathBuf,
    copy: EditCopy,
}

/// An upload of an edited remote file running on a worker.
struct Upload {
    rx: Receiver<UploadDone>,
    name: String,
    session: Arc<RemoteSession>,
    remote: PathBuf,
    /// The edited local copy (kept whenever the upload does not complete).
    local: PathBuf,
    /// Set when the app quits without waiting any longer: the worker then
    /// keeps the local copy whatever happens.
    abandon: Arc<AtomicBool>,
    /// The editor exited cleanly (shown as "편집 완료 (변경 없음)").
    edited: bool,
    /// What to show when the content turns out unchanged after an editor error.
    editor_status: String,
}

struct UploadDone {
    result: Result<(), String>,
    /// The content did not change: nothing was uploaded.
    unchanged: bool,
    /// Where the local copy was kept after a failure.
    kept: Option<PathBuf>,
}

/// What [`App::finish_uploads`] found at quit time.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UploadReport {
    /// Lines for stderr: where every unsent edit was kept and where it was
    /// meant to go.
    pub notes: Vec<String>,
    /// Some upload did not complete.
    pub failed: bool,
}

/// Uploads an edited copy over a remote file (`local`, `remote`); tests
/// inject slow or failing fakes.
pub type Uploader =
    Arc<dyn Fn(&RemoteSession, &Path, &Path, &[u8]) -> Result<(), String> + Send + Sync>;

/// A command line command waiting for the main loop to suspend the TUI.
struct ShellJob {
    cmd: String,
    cwd: PathBuf,
    /// Set for a remote panel: the command runs there over `ssh -t`.
    session: Option<Arc<RemoteSession>>,
}

/// An in-flight text-or-not decision for a file without a rule.
struct ProbeLoad {
    rx: Receiver<Result<bool, String>>,
    req: ProbeReq,
}

/// One text-probe request with the UI state it was made in; a result is only
/// applied while `id` is still the newest generation and that state holds.
struct ProbeReq {
    id: u64,
    path: PathBuf,
    active: usize,
    cwd: PathBuf,
    /// The host the file lives on (`None`: local).
    session: Option<Arc<RemoteSession>>,
    /// Said again once the probe's own outcome has set the status.
    note: Option<String>,
}

/// Computes one preview off the UI thread; tests may swap in a gated fake.
pub type PreviewRunner = Arc<dyn Fn(&std::path::Path) -> Preview + Send + Sync>;

/// Reads the F3 viewer's file off the UI thread; tests may swap in a gated fake.
pub type ViewerLoader = Arc<dyn Fn(&std::path::Path) -> Preview + Send + Sync>;

/// An entry inside an archive, read by a worker (Quick View only).
#[derive(Debug, Clone)]
pub struct ArchiveItem {
    sess: Arc<crate::archive_io::ArchiveSession>,
    /// The folders of the archive that hold the entry.
    inner: Vec<String>,
    name: String,
    /// A file (a folder or link only gets a one-line note).
    file: bool,
}

/// What the preview shows: a path and, for remote panels, the session
/// that can read it (the same path on another host is a different target).
#[derive(Debug, Clone)]
pub struct PreviewTarget {
    pub path: PathBuf,
    pub session: Option<Arc<RemoteSession>>,
    archive: Option<ArchiveItem>,
}

impl PartialEq for PreviewTarget {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && match (&self.session, &other.session) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
            && match (&self.archive, &other.archive) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(&a.sess, &b.sess),
                _ => false,
            }
    }
}

/// Dev-mode preview bookkeeping: debounce, latest-wins ids, last result.
pub struct PreviewState {
    /// Target under the cursor that the preview should show.
    wanted: Option<PreviewTarget>,
    wanted_at: Instant,
    /// A request for `wanted` has been started (or is done).
    requested: bool,
    /// A worker is running; at most one at a time. The newest wanted path
    /// waits (as the single pending request) until its result arrives.
    in_flight: bool,
    /// Results with another id are stale and dropped.
    latest_id: u64,
    shown: Option<(PreviewTarget, Preview)>,
    tx: Sender<(u64, PreviewTarget, Preview)>,
    rx: Receiver<(u64, PreviewTarget, Preview)>,
    /// Set when the worker's result is no longer wanted (an archive
    /// extraction gives up on it); each request gets a fresh one.
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

impl PreviewState {
    fn shown_for_wanted(&self) -> Option<&Preview> {
        match (&self.wanted, &self.shown) {
            (Some(w), Some((p, pv))) if w == p => Some(pv),
            _ => None,
        }
    }

    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            wanted: None,
            wanted_at: Instant::now(),
            requested: false,
            in_flight: false,
            latest_id: 0,
            shown: None,
            tx,
            rx,
            cancel: Arc::default(),
        }
    }

    /// Tell the running worker to stop; the next one starts clean.
    fn cancel_in_flight(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        self.cancel = Arc::default();
    }
}

/// An F4 edit waiting for the main loop to suspend the TUI and run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditJob {
    pub argv: Vec<OsString>,
    pub panel: usize,
    pub name: OsString,
}

/// The background job that runs now (the queue holds the ones that wait).
pub struct RunningJob {
    pub handle: JobHandle,
    pub view: ProgressView,
    pub kind: JobKind,
    /// Its place in the queue ([`App::queue`]).
    pub id: JobId,
    /// Esc was pressed; keep the "취소 중…" status until the worker finishes.
    pub cancelling: bool,
    /// Panel the job was started from, and its directory at that time.
    pub src_panel: usize,
    pub src_cwd: PathBuf,
    /// The host that folder was on (`None`: this computer).
    pub src_server: Option<usize>,
}

/// A confirmed job. Everything it needs was taken when the user confirmed;
/// what the panels show later does not matter to it.
pub struct Queued {
    what: What,
    /// Copy or move: how the progress and the summary talk.
    kind: JobKind,
    /// The panel the sources were picked in and where it was then (host and
    /// folder): only there is the selection cleared when it is done.
    src_panel: usize,
    src_at: (Option<usize>, PathBuf),
}

/// What a queued job does. A new kind of job is a new variant here, its
/// start in [`App::start_queued`], and a [`tasks::Kind`].
enum What {
    /// Local copy / move. `expect`: what each source was when confirmed.
    Local {
        spec: JobSpec,
        expect: Vec<(PathBuf, SrcKind)>,
    },
    /// Copy / move with a remote side (scp / ssh).
    Transfer {
        spec: transfer::TransferSpec,
        expect: Vec<(PathBuf, SrcKind)>,
    },
    Extract(ExtractSpec),
    /// The copies planned in the folder compare (it checks its own sources).
    Batches(Vec<crate::job::CopyBatch>),
    /// Local delete to the trash.
    Trash {
        paths: Vec<PathBuf>,
        expect: Vec<(PathBuf, tasks::Stamp)>,
        /// Finished jobs that ended badly, by resolved paths: the worker
        /// stops what turns out to be one of theirs (empty: the user was
        /// asked about the problem and said yes).
        blockers: Vec<(JobId, Vec<PathBuf>)>,
    },
}

/// Where the job list's cursor is: on a job (it follows the job when rows
/// move) and, as a fallback, on a row.
#[derive(Debug, Clone, Copy)]
struct ListPos {
    id: Option<JobId>,
    row: usize,
}

/// What a key means to the job question on screen.
enum QuestionKey {
    /// Taken as part of typing: nothing happens, the guard restarts.
    Swallow,
    /// For the question itself.
    Dialog,
    /// Not for the question: it waits and the key goes on underneath.
    Elsewhere,
}

/// A job's question that is on screen (kept so it can go back to waiting).
#[derive(Debug, Clone)]
enum Asked {
    Conflict(PathBuf),
    Large(u64),
}

/// How a finished job ended for the queue.
struct Ending {
    state: tasks::State,
    /// The paths later waiting deletes must not touch.
    hold: Vec<PathBuf>,
    /// Items left undone.
    undone: usize,
}

/// What the end of a job means for the line behind it. `exact`: the report's
/// `done_sources` lists every source that was fully handled (copy / move);
/// otherwise (an extraction, the folder compare) only the counts tell.
fn ending(exact: bool, paths: &[PathBuf], report: &OpReport) -> Ending {
    let counted = report.skipped + report.partial + report.changed;
    match &report.outcome {
        OpOutcome::Cancelled => Ending {
            state: tasks::State::Cancelled,
            hold: paths.to_vec(),
            undone: paths.len(),
        },
        OpOutcome::Failed(_) => Ending {
            state: tasks::State::Failed,
            hold: paths.to_vec(),
            undone: paths.len(),
        },
        OpOutcome::Done => {
            let missing: Vec<PathBuf> = if exact {
                let done: std::collections::HashSet<&PathBuf> =
                    report.done_sources.iter().collect();
                paths
                    .iter()
                    .filter(|p| !done.contains(p))
                    .cloned()
                    .collect()
            } else {
                Vec::new()
            };
            if counted > 0 {
                // something was left behind and we cannot tell which source
                // it belonged to: every overlap is held
                Ending {
                    state: tasks::State::Partial,
                    hold: paths.to_vec(),
                    undone: counted,
                }
            } else if !missing.is_empty() {
                Ending {
                    state: tasks::State::Partial,
                    undone: missing.len(),
                    hold: missing,
                }
            } else {
                Ending {
                    state: tasks::State::Done,
                    hold: Vec::new(),
                    undone: 0,
                }
            }
        }
    }
}

/// What [`App::enqueue`] needs to put a confirmed job in the line.
struct Plan {
    meta: tasks::Meta,
    what: What,
    kind: JobKind,
    /// The job works on the folder the active panel is in: its selection is
    /// cleared when it is done.
    own_folder: bool,
    /// What leaves the selection when it is confirmed, when that is not the
    /// job's own paths (an extraction: the entries inside the archive).
    selected: Option<Vec<PathBuf>>,
}

impl Plan {
    fn new(
        kind: tasks::Kind,
        from: String,
        to: String,
        paths: Vec<PathBuf>,
        what: What,
        jk: JobKind,
    ) -> Plan {
        Plan {
            meta: tasks::Meta {
                kind,
                from,
                to,
                paths,
                destructive: matches!(kind, tasks::Kind::Trash | tasks::Kind::Move),
                exact: matches!(what, What::Local { .. } | What::Transfer { .. }),
                selection: None,
                real: tasks::Real::Spelled,
                host: match &what {
                    What::Transfer { spec, .. } => spec.src.session().map(|s| s.name.clone()),
                    _ => None,
                },
                idx: Default::default(),
            },
            what,
            kind: jk,
            own_folder: true,
            selected: None,
        }
    }

    fn taking(mut self, from: &[PathBuf]) -> Plan {
        self.selected = Some(from.to_vec());
        self
    }

    /// The folder compare's copies own no folder: nothing is deselected.
    fn without_source_folder(mut self) -> Plan {
        self.own_folder = false;
        self
    }
}

impl Queued {
    /// The name of a server this job needs that has dropped its connection.
    fn dead_server(&self) -> Option<String> {
        let What::Transfer { spec, .. } = &self.what else {
            return None;
        };
        [spec.src.session(), spec.dst.session()]
            .into_iter()
            .flatten()
            .find(|s| !s.is_alive())
            .map(|s| s.name.clone())
    }
}

/// What a background task is doing (and what to do when it ends).
enum BgKind {
    Trash,
    Undo,
    Mkdir {
        panel: usize,
        parent: PathBuf,
        name: String,
    },
    Rename {
        panel: usize,
        from: PathBuf,
        name: String,
    },
    /// Ctrl+R: `(old, new)` names in `dir`; `focus` is where the cursor goes.
    MultiRename {
        panel: usize,
        dir: PathBuf,
        pairs: Vec<(String, String)>,
        focus: Option<String>,
    },
    RemoteMkdir {
        panel: usize,
        parent: PathBuf,
        name: String,
        session: Arc<RemoteSession>,
    },
    RemoteRename {
        panel: usize,
        from: PathBuf,
        name: String,
        session: Arc<RemoteSession>,
    },
    RemoteDelete {
        panel: usize,
        cwd: PathBuf,
        paths: Vec<PathBuf>,
    },
    /// Download a remote file to a private temp dir for `purpose`.
    RemoteFetch {
        panel: usize,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        purpose: FetchPurpose,
    },
    /// Resolve a remote `cd` on the server.
    RemoteCd {
        panel: usize,
        session: Arc<RemoteSession>,
    },
    OpenOsTrash,
    /// Re-read config.toml, themes, keymap and assoc.
    ConfigReload,
    /// Write `theme.<mode> = name` to config.toml.
    ThemeSave {
        mode: Mode,
        name: String,
    },
    TrashList {
        panel: usize,
    },
    TrashRestore {
        panel: usize,
    },
    TrashPurge {
        panel: usize,
    },
}

type TrashListing = Result<Vec<TrashEntry>, String>;

enum BgResult {
    Trash(TrackedDelete),
    TrashList(TrashListing),
    OpenOsTrash(Result<(), String>),
    Settings(Box<Settings>, bool),
    ThemeSaved(Result<(), String>),
    /// Restore result, how many selected items had no known original
    /// location, plus the refreshed listing.
    TrashRestore(RestoreResult, usize, TrashListing),
    /// Purge result plus the refreshed listing.
    TrashPurge(PurgeReport, TrashListing),
    Undo(UndoApplied),
    Mkdir(std::io::Result<PathBuf>),
    Rename(std::io::Result<PathBuf>),
    MultiRename(Result<(), crate::rename::BatchError>),
    RemoteMkdir(Result<PathBuf, String>),
    RemoteRename(Result<PathBuf, String>),
    RemoteDelete(Result<(), String>),
    RemoteFetch(Result<EditCopy, String>),
    RemoteCd(Result<PathBuf, String>),
}

/// The F3 viewer's own load slot (independent of the shared [`BgTask`]).
/// Closing the viewer or starting another load drops the receiver, so a late
/// result of an abandoned load has nowhere to go.
struct ViewerLoad {
    rx: Receiver<Preview>,
}

/// A short blocking filesystem operation (trash, undo) running on a worker
/// thread; polled from [`App::tick`].
pub struct BgTask {
    rx: Receiver<BgResult>,
    kind: BgKind,
}

impl BgTask {
    fn spawn(kind: BgKind, work: impl FnOnce() -> BgResult + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(work());
        });
        Self { rx, kind }
    }
}

/// "name" or "name and N more" for the list of what a job works on.
fn sources_label(paths: &[PathBuf]) -> String {
    let first = paths
        .first()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    match paths.len() {
        0 | 1 => first,
        n => crate::tr!("{first} 외 {}개", "{first} +{} more", n - 1),
    }
}

/// Expand a leading `~` and resolve relative paths against `cwd`.
#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

/// Why an action is not done inside (or into) an archive panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveBlock {
    /// It would change the archive.
    ReadOnly,
    /// It needs a real folder.
    Unsupported,
}

/// Whether `action` may run when the active panel is in an archive (`here`)
/// or the other one is (`other`). Anything not listed here is fine.
fn archive_block(action: Action, here: bool, other: bool) -> Option<ArchiveBlock> {
    use Action::*;
    if here {
        return match action {
            Move | Mkdir | Rename | Delete | Edit | MultiRename | CompareDirs | CompareFiles
            | FindFiles | Undo | TrashView => Some(ArchiveBlock::ReadOnly),
            CommandLine | ConnectLeft | ConnectRight | OpenWith | Favorites | History | Tree
            | Hotlist1 | Hotlist2 | Hotlist3 | Hotlist4 | Hotlist5 | Hotlist6 | Hotlist7
            | Hotlist8 | Hotlist9 | CopyPath => Some(ArchiveBlock::Unsupported),
            Copy if other => Some(ArchiveBlock::ReadOnly),
            _ => None,
        };
    }
    if other {
        return match action {
            Copy | Move => Some(ArchiveBlock::ReadOnly),
            CompareDirs | CompareFiles => Some(ArchiveBlock::Unsupported),
            _ => None,
        };
    }
    None
}

fn archive_read_only() -> String {
    crate::i18n::t(
        "압축 파일 안에서는 읽기만 가능",
        "Read-only inside an archive",
    )
    .into()
}

fn archive_unsupported() -> String {
    crate::i18n::t(
        "압축 파일 안에서는 지원하지 않음",
        "Not supported inside an archive",
    )
    .into()
}

/// The first `max` bytes of archive entry `name` of folder `inner`, taken
/// out to a temp copy and read by `loader` (blocking: run it on a worker).
/// Setting `cancel` makes the extraction give up early.
fn archive_entry_preview(
    sess: &crate::archive_io::ArchiveSession,
    inner: &[String],
    name: &str,
    loader: &ViewerLoader,
    max: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Preview {
    let run = || -> Result<Preview, String> {
        let index = sess.index()?;
        let node = index.node(inner, name);
        let ordinal = node.and_then(|n| n.ordinal).ok_or_else(|| {
            crate::i18n::t("압축 파일에 없는 항목", "No such entry in the archive").to_string()
        })?;
        let real_size = node.map_or(0, |n| n.size);
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let file = tmp
            .path()
            .join(crate::archive::view_name(name, cfg!(windows)));
        crate::archive_io::extract_head_cancellable(
            &sess.path, sess.kind, ordinal, max, &file, cancel,
        )?;
        Ok(match loader(&file) {
            // the temp copy is cut: the entry's own size is the real one
            Preview::Binary { kind, .. } => Preview::Binary {
                size: real_size,
                kind,
            },
            other => other,
        })
    };
    run().unwrap_or_else(Preview::Error)
}

fn resolve_dest(input: &str, cwd: &std::path::Path) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let expanded = if input == "~" {
        home().unwrap_or_else(|| PathBuf::from(input))
    } else if let Some(rest) = input.strip_prefix("~/") {
        home().map_or_else(|| PathBuf::from(input), |h| h.join(rest))
    } else {
        PathBuf::from(input)
    };
    if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    }
}

/// The lines of the dialog shown when a failed batch could not be put back
/// completely: what is left under which name, and what to do.
fn stranded_lines(cause: &str, stranded: &[(String, String)]) -> Vec<String> {
    const SHOWN: usize = 10;
    let mut lines = vec![
        cause.to_string(),
        String::new(),
        crate::i18n::t(
            "되돌리지 못한 파일 (지금 이름 → 원래 이름):",
            "Files left behind (name now → original name):",
        )
        .into(),
    ];
    for (now, was) in stranded.iter().take(SHOWN) {
        lines.push(format!("  {now} → {was}"));
    }
    if stranded.len() > SHOWN {
        lines.push(crate::tr!(
            "  … 외 {}개",
            "  … and {} more",
            stranded.len() - SHOWN
        ));
    }
    lines.push(String::new());
    lines.push(
        crate::i18n::t(
            "이름을 직접 원래대로 바꿔 주세요.",
            "Rename them back by hand.",
        )
        .into(),
    );
    lines
}

/// "Already exists" question; `job` names the job it comes from (empty: no
/// line), since it may appear while the user does something else.
fn conflict_dialog(dest: &std::path::Path, job: &str) -> Dialog {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut message = vec![crate::tr!("이미 존재: {name}", "Already exists: {name}")];
    if !job.is_empty() {
        message.push(job.to_string());
    }
    // Default to Skip so a stray Enter never destroys data.
    Dialog::choice_with_default(
        crate::i18n::t("덮어쓰기 확인", "Confirm overwrite"),
        message,
        ["Overwrite", "Skip", "Overwrite all", "Skip all", "Cancel"]
            .map(String::from)
            .to_vec(),
        1,
    )
}

pub struct App {
    pub running: bool,
    pub panels: [Panel; 2],
    pub active: usize,
    pub status: Option<String>,
    pub shell: String,
    pub dialog: Option<(Dialog, PendingAction)>,
    pub job: Option<RunningJob>,
    /// The single background trash/undo task.
    pub task: Option<BgTask>,
    /// Confirmed copy / move / extract / delete jobs: the one that runs
    /// (in `job`, or in `task` for a delete) and the ones that wait.
    pub queue: tasks::Queue<Queued>,
    /// The queued job that `task` is running (a delete).
    task_job: Option<JobId>,
    /// The job list popup: the row the cursor is on.
    job_list: Option<ListPos>,
    /// The job the open conflict / big-extraction question is about.
    ask_job: Option<JobId>,
    /// Quit was confirmed: no job starts any more.
    quitting: bool,
    /// Paths of jobs being resolved on worker threads.
    resolving: Vec<(JobId, Receiver<tasks::Real>)>,
    /// A question that opened by itself ignores keys for this long.
    pub ask_guard: Duration,
    ask_ignore_until: Option<Instant>,
    /// How long the guard of the question on screen lasts (it slides by this
    /// much with every key it swallows).
    ask_guard_len: Duration,
    /// The question on screen, to put it back to waiting.
    ask_open: Option<Asked>,
    /// Rename failures to show once nothing else has the keyboard.
    stranded_waiting: Vec<(String, Vec<(String, String)>)>,
    /// The job whose question was answered last (its next question follows
    /// at once, so the guard before it is short).
    ask_answered: Option<(JobId, Instant)>,
    /// The monotonic clock the guard uses; tests replace it.
    pub mono: fn() -> Instant,
    /// The job confirmed just now (no other key since): its questions may
    /// open at once, as a single copy always did.
    ask_fresh: Option<JobId>,
    /// The user asked for this job's question (Alt+J, Enter on its row).
    ask_wanted: Option<JobId>,
    /// A conflict question that arrived while another dialog was open.
    pending_conflict: Option<PathBuf>,
    trash: Arc<dyn TrashBackend>,
    /// Per panel: showing the trash instead of its directory.
    pub trash_views: [Option<TrashView>; 2],
    /// Runs one undo op on the worker; tests may swap in a gated one.
    pub undo_runner: UndoRunner,
    pub undo: UndoStack,
    /// Background directory reader; tests may swap in a gated one.
    pub loader: Loader,
    next_load_id: u64,
    page_height: usize,
    /// Quick View: the other panel's area shows the cursor entry's preview
    /// (Classic layout, this run only).
    pub quick_view: bool,
    /// Width of the last drawn screen; Quick View needs room for two halves.
    term_width: u16,
    /// Effective theme for the current mode (after any color-depth fallback).
    pub theme: Theme,
    pub mode: Mode,
    /// Directory holding `config.toml` and `themes/`; `None` = defaults only.
    pub config_dir: Option<PathBuf>,
    /// Config-derived state (keymap, themes, assoc, warnings).
    pub settings: Settings,
    /// Whether the lists show file icons: the `icons` setting resolved.
    icons_on: bool,
    /// Resolves the setting; the real terminal check, a stub in tests.
    icons_resolve: fn(crate::icons::IconMode) -> bool,
    /// Terminal supports 24-bit color; otherwise themes are mapped to 256.
    truecolor: bool,
    /// A full-screen text page (help, key settings, warnings) over the panels.
    pub screen: Option<TextScreen>,
    /// `($VISUAL, $EDITOR)` as read at startup; tests inject values.
    pub editor_vars: (Option<String>, Option<String>),
    /// Runs the editor argv; tests may swap in a fake.
    pub editor_runner: EditorRunner,
    pending_edit: Option<EditJob>,
    /// The downloaded copy behind `pending_edit` when the file is remote.
    pending_remote_edit: Option<RemoteEditCtx>,
    /// Uploads of edited remote files in flight.
    uploads: Vec<Upload>,
    /// Uploads an edited copy; tests may swap in a fake.
    pub uploader: Uploader,
    /// Local copies of edits whose upload failed, for the report at quit.
    failed_copies: Vec<String>,
    /// Downloaded copies a background program may still be reading; they
    /// are removed with the app.
    keep_temp: Vec<tempfile::TempDir>,
    pub preview: PreviewState,
    pub preview_runner: PreviewRunner,
    /// Wait this long after the cursor stops before computing a preview.
    pub preview_debounce: Duration,
    /// The F3 file viewer (full screen).
    pub viewer: Option<Viewer>,
    pub viewer_loader: ViewerLoader,
    viewer_load: Option<ViewerLoad>,
    /// The session the open viewer's file lives on (`None`: a local file).
    viewer_session: Option<Arc<RemoteSession>>,
    /// The viewer shows a file inside an archive: no editing.
    viewer_readonly: bool,
    /// The size an extraction job asked about while another dialog was open.
    pending_large: Option<u64>,
    /// An extraction of at least this many bytes asks first.
    pub archive_ask_bytes: u64,
    /// The F9 popup menu (or theme picker).
    pub menu: Option<OpenMenu>,
    /// Starts association programs; tests inject a fake.
    pub launcher: SharedLauncher,
    /// Text detection for Enter on a file without a rule; tests inject fakes.
    pub text_probe: TextProbe,
    pending_run: Option<RunJob>,
    /// The open `:` command line.
    pub cmdline: Option<CmdLine>,
    /// The open quick-filter input (it edits the active panel's filter).
    pub filter_input: Option<FilterInput>,
    pub cmd_history: History,
    pending_shell: Option<ShellJob>,
    /// Shell used for `-c` commands (`$SHELL`, else `/bin/sh`).
    pub shell_path: OsString,
    /// Target of a bare `cd` / `cd ~`.
    pub home_dir: Option<PathBuf>,
    /// Per panel: where it was before its last directory change (`cd -`).
    prev_dirs: [Option<PathBuf>; 2],
    /// Whether leaving now should sync the shell's cwd (false: quit without cd).
    pub cd_on_exit: bool,
    /// The single probe worker in flight, if any.
    probe: Option<ProbeLoad>,
    /// A newer request waiting for the running probe to finish.
    probe_next: Option<ProbeReq>,
    probe_gen: u64,
    /// Results of background spawns, shown by `tick`.
    spawn_tx: Sender<String>,
    /// What the clipboard can use here (SSH, tmux, OS command).
    clip_env: crate::clipboard::ClipEnv,
    /// Runs the OS clipboard command on a worker thread.
    clip_runner: Arc<dyn crate::clipboard::ClipRunner>,
    /// An OSC 52 sequence waiting for the main loop to write it between frames.
    osc_out: Option<Vec<u8>>,
    /// An OS clipboard command is running: one at a time, so a held key
    /// cannot pile up processes and the newest copy is never overtaken.
    clip_busy: Arc<AtomicBool>,
    spawn_rx: Receiver<String>,
    /// Runs ssh; tests inject a fake.
    pub cmd: Arc<dyn Cmd>,
    /// ssh ControlPath template (`cm-%C` inside a private directory).
    pub control_path: PathBuf,
    /// Hosts from `~/.ssh/config`, merged with `[[servers]]` for the picker.
    pub ssh_hosts: Vec<SshHost>,
    /// `~/.ssh/config` to read in `configure`.
    pub ssh_config_path: Option<PathBuf>,
    /// Drive roots offered in the location menu (Windows; empty elsewhere).
    pub drives: Vec<PathBuf>,
    /// Per panel: the local directory to return to with `:local`.
    local_cwds: [Option<PathBuf>; 2],
    /// Per panel: generation of the connect attempt in flight.
    connecting: [Option<u64>; 2],
    connect_gen: u64,
    connect_tx: Sender<ConnectMsg>,
    connect_rx: Receiver<ConnectMsg>,
    /// Connects that need the terminal for ssh's prompts, in request order.
    pending_master: VecDeque<ConnectJob>,
    /// Language detected at startup; used when the config has no `lang`.
    pub base_lang: crate::i18n::Lang,
    /// Favorite folders (`favorites.toml`).
    pub favorites: crate::places::Hotlist,
    /// Local folders visited in this run.
    history: crate::places::History,
    /// The open directory tree (Alt+F10).
    pub tree: Option<crate::tree::TreeView>,
    /// The results of a file search (Alt+F7), full screen.
    pub search: Option<crate::search_view::SearchView>,
    /// The side-by-side file compare (Ctrl+K), full screen.
    pub compare: Option<crate::compare_view::CompareView>,
    /// The folder compare (Ctrl+Y), full screen.
    pub dircmp: Option<crate::dircmp_view::DirCmpView>,
    /// The multi-rename form (Ctrl+R), full screen.
    pub rename: Option<crate::rename_view::RenameForm>,
    /// Generation of `tree`: listings for an older tree are dropped.
    tree_gen: u64,
    tree_tx: Sender<TreeListing>,
    tree_rx: Receiver<TreeListing>,
    /// Reads a tree folder (blocking, on a worker); replaceable in tests.
    pub tree_reader: TreeReader,
    /// Tree folders waiting for a reader, and readers running (any tree).
    tree_queue: VecDeque<PathBuf>,
    tree_running: usize,
    /// The expand-all in progress, and how many workers (it and the ones
    /// abandoned while stuck in a read) are alive.
    tree_walk: Option<TreeWalk>,
    tree_walk_id: u64,
    walkers_live: Arc<std::sync::atomic::AtomicUsize>,
    pub tree_device: TreeDevice,
    /// The properties popup (Alt+I) and its reader.
    pub props: crate::props::Props,
    /// Most folders an expand-all reads.
    pub tree_walk_cap: usize,
    /// Most subfolders an expand-all lets itself list in all.
    pub tree_walk_listed_cap: usize,
    /// A short message under the tree.
    tree_note: Option<String>,
    /// The whole-disk search, and when a typed query starts it.
    tree_find: Option<TreeFind>,
    tree_find_id: u64,
    /// (due, set): when it starts, and when the clock said it was set.
    find_due: Option<(std::time::SystemTime, std::time::SystemTime)>,
    /// How long typing must pause before a whole-disk search starts.
    pub tree_find_debounce: Duration,
    /// Most matches a whole-disk search keeps.
    pub tree_find_cap: usize,
    /// Each panel's folder as last recorded in `history`.
    seen: [Option<PathBuf>; 2],
    /// The one worker that writes favorites, in order (started on first use).
    fav_saver: Option<Sender<(PathBuf, crate::places::Hotlist)>>,
    /// Favorites saves sent but not written yet.
    fav_pending: Arc<std::sync::atomic::AtomicUsize>,
    /// `favorites.toml` was unreadable at start: keep a copy before the
    /// first save replaces it.
    fav_backup: Arc<std::sync::atomic::AtomicBool>,
    /// Answers about local folders chosen for a remote panel: listable?
    place_tx: Sender<(PathBuf, bool)>,
    place_rx: Receiver<(PathBuf, bool)>,
    /// The folders being asked about, and the latest choice: the only one
    /// that is acted on.
    place_asked: Vec<PathBuf>,
    place_wanted: Option<PlaceChoice>,
    pub place_check: PlaceCheck,
    /// Answers about a hotlist pair: (request id, left listable, right
    /// listable). Only the latest request (`pair_wanted`) is acted on.
    pair_tx: Sender<PairAnswer>,
    pair_rx: Receiver<PairAnswer>,
    pair_wanted: Option<PairChoice>,
    pair_seq: u64,
    /// Pair checks started and not answered yet.
    pair_running: usize,
    /// The time source of the Classic clock (fixed in tests).
    pub clock: fn() -> std::time::SystemTime,
    /// Minute (since the epoch) the clock last showed.
    drawn_minute: Option<i64>,
}

/// A prompt answered after its panels moved (a connect or a load landed).
fn panels_changed_msg() -> &'static str {
    crate::i18n::t("패널이 바뀌어 작업을 취소함", "Panels changed, cancelled")
}

/// The text being typed in the quick filter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterInput {
    /// The panel whose filter this edits (the one active when it opened).
    pub panel: usize,
    pub value: String,
    /// Cursor as a char index.
    pub cursor: usize,
}

/// Which panel was active and where each one was (server and folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelsAt {
    active: usize,
    at: [(Option<usize>, PathBuf); 2],
}

impl Default for App {
    fn default() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::new(cwd.clone(), cwd)
    }
}

impl App {
    pub fn new(left: PathBuf, right: PathBuf) -> Self {
        Self::with_trash(left, right, trash::system_store())
    }

    pub fn with_trash(left: PathBuf, right: PathBuf, trash: Arc<dyn TrashBackend>) -> Self {
        let (spawn_tx, spawn_rx) = mpsc::channel();
        let (place_tx, place_rx) = mpsc::channel();
        let (pair_tx, pair_rx) = mpsc::channel();
        let (tree_tx, tree_rx) = mpsc::channel();
        let (connect_tx, connect_rx) = mpsc::channel();
        let shell = std::env::var("SHELL")
            .ok()
            .and_then(|s| {
                std::path::Path::new(&s)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "sh".to_string());
        let undo_store = Arc::clone(&trash);
        Self {
            running: true,
            panels: [Panel::new(left), Panel::new(right)],
            active: 0,
            status: None,
            shell,
            dialog: None,
            job: None,
            task: None,
            queue: tasks::Queue::new(),
            task_job: None,
            job_list: None,
            ask_job: None,
            quitting: false,
            resolving: Vec::new(),
            ask_guard: Duration::ZERO,
            ask_ignore_until: None,
            ask_guard_len: Duration::ZERO,
            ask_open: None,
            stranded_waiting: Vec::new(),
            ask_answered: None,
            mono: Instant::now,
            ask_fresh: None,
            ask_wanted: None,
            pending_conflict: None,
            trash,
            trash_views: [None, None],
            undo_runner: Arc::new(move |op| UndoStack::apply_with_store(op, &*undo_store)),
            undo: UndoStack::default(),
            loader: Loader::default(),
            next_load_id: 0,
            page_height: 1,
            quick_view: false,
            term_width: 80,
            theme: theme::builtin("mdir").expect("mdir is built in"),
            mode: Mode::Classic,
            config_dir: None,
            settings: config::load_settings(None),
            icons_on: false,
            // Tests never look at the real terminal: only a forced `nerd` is on.
            icons_resolve: if cfg!(test) {
                |m| m == crate::icons::IconMode::Nerd
            } else {
                crate::nerdfont::system_resolve
            },
            truecolor: true,
            screen: None,
            editor_vars: (std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok()),
            editor_runner: editor::system_runner(),
            pending_edit: None,
            pending_remote_edit: None,
            uploads: Vec::new(),
            uploader: Arc::new(remote_ops::upload_replace),
            failed_copies: Vec::new(),
            keep_temp: Vec::new(),
            preview: PreviewState::new(),
            preview_runner: Arc::new(preview::preview_path),
            preview_debounce: Duration::from_millis(80),
            viewer: None,
            viewer_loader: Arc::new(|p| preview::preview_path_with(p, preview::Limits::VIEWER)),
            viewer_load: None,
            viewer_session: None,
            viewer_readonly: false,
            pending_large: None,
            archive_ask_bytes: crate::archive::ASK_BYTES,
            menu: None,
            launcher: launcher::system_launcher(),
            text_probe: Arc::new(probe_text),
            pending_run: None,
            cmdline: None,
            filter_input: None,
            rename: None,
            cmd_history: History::default(),
            pending_shell: None,
            shell_path: cmdline::default_shell(
                std::env::var_os("SHELL"),
                std::env::var_os("PATH"),
                cfg!(windows),
            ),
            home_dir: dirs::home_dir(),
            prev_dirs: [None, None],
            cd_on_exit: true,
            probe: None,
            probe_next: None,
            probe_gen: 0,
            clip_env: if cfg!(test) {
                crate::clipboard::ClipEnv {
                    ssh: false,
                    tmux: false,
                    os: None,
                }
            } else {
                crate::clipboard::ClipEnv::detect()
            },
            clip_runner: Arc::new(crate::clipboard::RealRunner {
                timeout: crate::clipboard::OS_TIMEOUT,
            }),
            osc_out: None,
            clip_busy: Arc::new(AtomicBool::new(false)),
            spawn_tx,
            spawn_rx,
            cmd: Arc::new(SystemCmd),
            // Windows OpenSSH has no ControlMaster: an empty path means
            // one connection per command (see remote::uses_master)
            control_path: if cfg!(windows) {
                PathBuf::new()
            } else {
                session::control_path(dirs::cache_dir().as_deref(), current_uid())
            },
            ssh_hosts: Vec::new(),
            ssh_config_path: None,
            drives: crate::platform::drive_roots(),
            local_cwds: [None, None],
            connecting: [None, None],
            connect_gen: 0,
            connect_tx,
            connect_rx,
            pending_master: VecDeque::new(),
            base_lang: crate::i18n::Lang::default(),
            favorites: crate::places::Hotlist::default(),
            history: crate::places::History::default(),
            seen: [None, None],
            tree: None,
            search: None,
            compare: None,
            dircmp: None,
            tree_gen: 0,
            tree_tx,
            tree_rx,
            tree_reader: Arc::new(crate::tree::read_subdirs),
            tree_queue: VecDeque::new(),
            tree_running: 0,
            tree_walk: None,
            tree_walk_id: 0,
            walkers_live: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            tree_device: Arc::new(crate::search::device_of),
            props: crate::props::Props::new(),
            tree_walk_cap: crate::tree::WALK_CAP,
            tree_walk_listed_cap: crate::tree::WALK_LISTED_CAP,
            tree_note: None,
            tree_find: None,
            tree_find_id: 0,
            find_due: None,
            tree_find_debounce: Duration::from_millis(250),
            tree_find_cap: crate::tree::FIND_CAP,
            fav_saver: None,
            fav_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            fav_backup: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            place_tx,
            place_rx,
            place_asked: Vec::new(),
            place_wanted: None,
            pair_tx,
            pair_rx,
            pair_wanted: None,
            pair_seq: 0,
            pair_running: 0,
            // listable, not just there: a locked folder keeps the panel
            place_check: Arc::new(|dir| std::fs::read_dir(dir).is_ok()),
            clock: std::time::SystemTime::now,
            drawn_minute: None,
        }
    }

    /// Load the config from `config_dir` (synchronous file IO, deliberately:
    /// it runs once before the first draw, when there is no UI to block; later
    /// reloads and theme saves use the background runner) and adopt it. `colorterm` is the `COLORTERM` value, injected so
    /// tests do not depend on the environment. Warnings from every source go to
    /// the status line (first one plus a count).
    pub fn configure(&mut self, config_dir: Option<PathBuf>, colorterm: Option<&str>) {
        self.config_dir = config_dir;
        self.truecolor = theme::supports_truecolor(colorterm);
        self.reload_settings();
        // the panels were listed before the loader knew owners are wanted
        if self.loader.wants_owner() {
            self.reload_both();
        }
        if let Some(path) = self.ssh_config_path.clone() {
            let (hosts, warnings) = servers::load_ssh_config(&path);
            self.ssh_hosts = hosts;
            self.settings.warnings.extend(warnings);
        }
        let loaded = crate::places::load_favorites_checked(self.config_dir.as_deref());
        self.favorites = loaded.list;
        self.fav_backup.store(loaded.broken, Ordering::SeqCst);
        self.settings.warnings.extend(loaded.warnings);
        if let Some(s) = config::warning_summary(&self.settings.warnings) {
            self.status = Some(s);
        }
    }

    /// Re-read config, themes, keymap and assoc from `config_dir`.
    /// Synchronous: only for startup, before the first draw.
    fn reload_settings(&mut self) {
        self.settings = config::load_settings(self.config_dir.as_deref());
        self.apply_theme();
        self.apply_lang();
        self.apply_icons();
        self.apply_owner_lookup();
    }

    /// Tell the loader whether any column set shows owners. Returns true when
    /// it was just switched on (listings already shown have no owner names).
    fn apply_owner_lookup(&mut self) -> bool {
        let want = self.settings.columns.uses(crate::classic::Column::Owner);
        let was = self.loader.wants_owner();
        self.loader.set_want_owner(want);
        want && !was
    }

    /// Re-read config, themes, keymap and assoc on the background runner; the
    /// result is applied from [`App::tick`].
    pub fn reload_config(&mut self) {
        if self.task.is_some() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let dir = self.config_dir.clone();
        let resolve_icons = self.icons_resolve;
        self.task = Some(BgTask::spawn(BgKind::ConfigReload, move || {
            let settings = config::load_settings(dir.as_deref());
            // `auto` reads a file, so it is decided here, off the UI thread
            let icons_on = resolve_icons(settings.icons);
            BgResult::Settings(Box::new(settings), icons_on)
        }));
        self.status = Some(crate::i18n::t("설정 읽는 중…", "Reloading config…").into());
    }

    fn close_hint(&self) -> String {
        let keys: Vec<String> = self
            .settings
            .keymap
            .keys_for(Context::Viewer, Action::Quit)
            .iter()
            .map(ToString::to_string)
            .collect();
        crate::tr!("{}: 닫기", "{}: close", keys.join("/"))
    }

    fn open_screen(&mut self, title: &str, lines: Vec<String>) {
        self.status = None;
        self.invalidate_probe();
        self.screen = Some(TextScreen::new(title, lines, self.close_hint()));
    }

    /// F1: every binding of the current keymap.
    pub fn open_help(&mut self) {
        let lines = screen::help_lines(&self.settings.keymap);
        self.open_screen(crate::i18n::t("도움말", "Help"), lines);
    }

    /// Config file location plus the current bindings.
    pub fn open_key_settings(&mut self) {
        let path = self.config_dir.as_deref().map(config::config_file);
        let exists = path.as_deref().is_some_and(std::path::Path::is_file);
        let preset = self
            .settings
            .config
            .keys
            .preset
            .clone()
            .unwrap_or_else(|| "mdir".to_string());
        let lines =
            screen::key_settings_lines(path.as_deref(), exists, &preset, &self.settings.keymap);
        self.open_screen(crate::i18n::t("키 설정", "Key settings"), lines);
    }

    pub fn open_warnings(&mut self) {
        let lines = if self.settings.warnings.is_empty() {
            vec![crate::i18n::t("경고 없음", "No warnings").to_string()]
        } else {
            self.settings.warnings.clone()
        };
        self.open_screen(crate::i18n::t("설정 경고", "Config warnings"), lines);
    }

    pub fn open_main_menu(&mut self) {
        let mut warnings = crate::i18n::t("설정 경고 보기", "View config warnings").to_string();
        if !self.settings.warnings.is_empty() {
            warnings.push_str(&format!(" ({})", self.settings.warnings.len()));
        }
        let mut items: Vec<String> = [
            crate::i18n::t("테마 선택", "Choose theme"),
            crate::i18n::t("숨김 파일 보기 토글", "Toggle hidden files"),
            crate::i18n::t("키 설정 보기", "View key settings"),
            crate::i18n::t("설정 다시 읽기", "Reload config"),
        ]
        .map(String::from)
        .to_vec();
        items.push(warnings);
        items.push(crate::i18n::t("연결 프로그램 선택", "Choose program").to_string());
        items.push(crate::i18n::t("즐겨찾기 (F11)", "Favorites (F11)").to_string());
        items.push(crate::i18n::t("최근 경로 (F12)", "History (F12)").to_string());
        items.push(
            crate::i18n::t("디렉터리 트리 (Alt+F10)", "Directory tree (Alt+F10)").to_string(),
        );
        items.push(crate::i18n::t("정렬 (Ctrl+S)", "Sort (Ctrl+S)").to_string());
        items.push(crate::i18n::t("파일 찾기 (Alt+F7)", "Find files (Alt+F7)").to_string());
        items.push(crate::i18n::t("이름 일괄 변경 (Ctrl+R)", "Rename many (Ctrl+R)").to_string());
        items.push(crate::i18n::t("파일 내용 비교 (Ctrl+K)", "Compare files (Ctrl+K)").to_string());
        items.push(crate::i18n::t("폴더 비교 (Ctrl+Y)", "Compare folders (Ctrl+Y)").to_string());
        items.push(crate::i18n::t("빠른 보기 (Ctrl+Q)", "Quick view (Ctrl+Q)").to_string());
        items.push(crate::i18n::t("열 구성 전환 (Ctrl+L)", "Next column set (Ctrl+L)").to_string());
        items.push(crate::i18n::t("작업 목록 (Alt+J)", "Job list (Alt+J)").to_string());
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("메뉴", "Menu"), items, 0),
            kind: MenuKind::Main,
        });
    }

    /// F11: "add the current folder", then the favorites with their
    /// numbers, labels and separators; the cursor on row `cursor`.
    fn open_favorites(&mut self, cursor: usize) {
        let mut items =
            vec![crate::i18n::t("+ 현재 폴더 추가", "+ Add current folder").to_string()];
        let mut notes = vec![String::new()];
        let mut rules = vec![false];
        for (i, e) in self.favorites.entries().iter().enumerate() {
            let num = match self.favorites.number_of(i) {
                Some(n) => format!("{n} "),
                None => "  ".to_string(),
            };
            match e {
                crate::places::HotEntry::Separator => {
                    items.push(String::new());
                    notes.push(String::new());
                    rules.push(true);
                }
                crate::places::HotEntry::Pair { left, right, label } => {
                    let shown = pair_text(left, right);
                    match label {
                        Some(l) => {
                            items.push(format!("{num}⇄ {l}"));
                            notes.push(shown);
                        }
                        None => {
                            items.push(format!("{num}{shown}"));
                            notes.push(String::new());
                        }
                    }
                    rules.push(false);
                }
                crate::places::HotEntry::Dir { path, label } => {
                    let shown = ui::tilde_path(path);
                    match label {
                        Some(l) => {
                            items.push(format!("{num}{l}"));
                            notes.push(shown);
                        }
                        None => {
                            items.push(format!("{num}{shown}"));
                            notes.push(String::new());
                        }
                    }
                    rules.push(false);
                }
            }
        }
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("즐겨찾기", "Favorites"), items, cursor)
                .keeping_end_after(2)
                .with_notes(notes)
                .with_rules(rules),
            kind: MenuKind::Favorites,
        });
    }

    /// Ctrl+1..9: go to favorite number `n` without opening the list.
    fn jump_favorite(&mut self, n: usize) {
        match self.favorites.numbered_entry(n).cloned() {
            Some(e) => self.go_to_entry(e),
            None => {
                self.status = Some(crate::tr!(
                    "즐겨찾기 {n}번이 없음",
                    "There is no favorite number {n}"
                ));
            }
        }
    }

    /// Ctrl+S: the sort keys, the cursor on the current one (choosing it
    /// again turns the order round).
    fn open_sort(&mut self) {
        let now = self.active_panel().sort;
        let items = crate::panel::SortKey::ALL
            .iter()
            .map(|&k| {
                if k == now.key {
                    format!("✓ {}", now.label())
                } else {
                    format!("  {}", k.label())
                }
            })
            .collect();
        let at = crate::panel::SortKey::ALL
            .iter()
            .position(|&k| k == now.key)
            .unwrap_or(0);
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("정렬", "Sort"), items, at),
            kind: MenuKind::Sort,
        });
    }

    /// F12: the local folders visited in this run, newest first.
    fn open_history(&mut self) {
        self.track_history();
        let paths = self.history.paths();
        let items = paths.iter().map(|p| ui::tilde_path(p)).collect();
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("최근 경로", "History"), items, 0).keeping_end(),
            kind: MenuKind::History(paths),
        });
    }

    /// Record each local panel's folder when it changed since last time.
    fn track_history(&mut self) {
        for i in 0..2 {
            let p = &self.panels[i];
            if p.location.is_remote() || p.location.is_archive() || p.loading.is_some() {
                continue;
            }
            if self.seen[i].as_ref() != Some(&p.cwd) {
                self.seen[i] = Some(p.cwd.clone());
                self.history.visit(&p.cwd);
            }
        }
    }

    /// The folder "add to favorites" would add, or `None` with the reason
    /// in the status line (a remote folder, or one already in the list).
    fn favorite_candidate(&mut self) -> Option<PathBuf> {
        let panel = self.active_panel();
        if panel.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 폴더는 즐겨찾기에 추가할 수 없음",
                    "Remote folders cannot be added to favorites",
                )
                .into(),
            );
            return None;
        }
        let cwd = panel.cwd.clone();
        if cwd.to_str().is_none() {
            let shown = cwd.to_string_lossy().into_owned();
            self.status = Some(crate::tr!(
                "UTF-8이 아닌 경로는 즐겨찾기에 넣을 수 없음: {shown}",
                "A path that is not UTF-8 cannot be a favorite: {shown}"
            ));
            return None;
        }
        if self.favorites.contains(&cwd) {
            let shown = ui::tilde_path(&cwd);
            self.status = Some(crate::tr!(
                "이미 즐겨찾기에 있음: {shown}",
                "Already in favorites: {shown}"
            ));
            return None;
        }
        Some(cwd)
    }

    fn add_favorite(&mut self) {
        if let Some(cwd) = self.favorite_candidate() {
            let _ = self.add_favorite_path(&cwd, None);
        }
    }

    /// Add `path`; `false` when it was already there.
    fn add_favorite_path(&mut self, path: &Path, label: Option<&str>) -> bool {
        let shown = ui::tilde_path(path);
        if !self.favorites.add(path, label) {
            self.status = Some(crate::tr!(
                "이미 즐겨찾기에 있음: {shown}",
                "Already in favorites: {shown}"
            ));
            return false;
        }
        self.status = Some(crate::tr!(
            "즐겨찾기에 추가: {shown}",
            "Added to favorites: {shown}"
        ));
        self.save_favorites();
        true
    }

    /// Shift+Enter / `a`: ask for a label, then add the current folder.
    /// The remote and "already there" checks come before the question.
    fn ask_favorite_label(&mut self, row: usize) {
        let Some(path) = self.favorite_candidate() else {
            self.menu = None;
            return;
        };
        self.menu = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("즐겨찾기 추가", "Add favorite"),
                crate::i18n::t("표시 이름 (비우면 경로):", "Label (empty = show the path):"),
                "",
            ),
            PendingAction::FavoriteAdd { path, row },
        ));
    }

    /// F2 / `r` on row `row`: ask for the label of that folder.
    fn ask_favorite_rename(&mut self, row: usize) {
        let Some(e) = row
            .checked_sub(1)
            .and_then(|i| self.favorites.entries().get(i))
        else {
            return;
        };
        if e.is_separator() {
            return;
        }
        let target = e.clone();
        let current = e.label().unwrap_or("").to_string();
        self.menu = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("이름 붙이기", "Label"),
                crate::i18n::t("표시 이름 (비우면 경로):", "Label (empty = show the path):"),
                &current,
            ),
            PendingAction::FavoriteLabel { target, row },
        ));
    }

    /// Keys that only the favorites list has. `true` when handled.
    fn favorites_menu_action(&mut self, action: Action, row: usize) -> bool {
        let entry = row.checked_sub(1);
        match action {
            Action::Rename => self.ask_favorite_rename(row),
            Action::AddLabeled => self.ask_favorite_label(row),
            Action::AddPair => {
                self.menu = None;
                self.add_favorite_pair();
            }
            Action::AddPairLabeled => self.ask_favorite_pair_label(row),
            Action::ItemUp | Action::ItemDown => {
                let delta = if action == Action::ItemUp { -1 } else { 1 };
                if let Some(to) = entry.and_then(|i| self.favorites.move_by(i, delta)) {
                    self.open_favorites(to + 1);
                    self.save_favorites();
                }
            }
            Action::Separator => {
                if let Some(at) = entry.and_then(|i| self.favorites.insert_separator_after(i)) {
                    self.open_favorites(at + 1);
                    self.save_favorites();
                }
            }
            _ => return false,
        }
        true
    }

    /// A digit in the favorites list: go to that numbered folder or pair.
    fn favorites_digit(&mut self, n: usize) {
        if let Some(e) = self.favorites.numbered_entry(n).cloned() {
            self.menu = None;
            self.go_to_entry(e);
        }
    }

    /// Go to a hotlist entry: a folder in the active panel, or both panels
    /// at once for a pair. A separator is nothing to go to.
    fn go_to_entry(&mut self, entry: crate::places::HotEntry) {
        match entry {
            crate::places::HotEntry::Dir { path, .. } => self.go_to_place(path),
            crate::places::HotEntry::Pair { left, right, .. } => self.go_to_pair(left, right),
            crate::places::HotEntry::Separator => {}
        }
    }

    /// Move the left panel to `left` and the right one to `right`, but only
    /// when both can be read (checked on a worker: a stat can hang on a dead
    /// mount); otherwise neither moves and the status says which folder.
    fn go_to_pair(&mut self, left: PathBuf, right: PathBuf) {
        if self.trash_views.iter().any(Option::is_some) {
            self.status = Some(pair_unsupported());
            return;
        }
        // the later choice wins over a folder still being checked
        self.place_wanted = None;
        self.pair_seq += 1;
        let spot = |p: &Panel| PanelSpot {
            cwd: p.cwd.clone(),
            loading: p.loading.as_ref().map(|l| l.dir.clone()),
            remote: p.location.is_remote(),
            archive: p.location.is_archive(),
        };
        self.pair_wanted = Some(PairChoice {
            id: self.pair_seq,
            left,
            right,
            generation: self.connect_gen,
            from: [spot(&self.panels[0]), spot(&self.panels[1])],
            asked: false,
        });
        self.status = None;
        self.start_pair_check();
        if self.pair_waits() {
            self.status = Some(place_wait_msg().into());
        }
    }

    /// Whether the latest pair choice is queued: no check started for it.
    fn pair_waits(&self) -> bool {
        self.pair_wanted.as_ref().is_some_and(|w| !w.asked)
    }

    /// Forget a pair still being checked (something else was chosen).
    fn cancel_pair(&mut self) {
        if self.pair_wanted.take().is_some() && self.status.as_deref() == Some(place_wait_msg()) {
            self.status = None;
        }
    }

    /// Ask about the latest pair on a worker, unless that is already under
    /// way or too many checks are running.
    fn start_pair_check(&mut self) {
        if self.pair_running >= PLACE_CHECKS {
            return;
        }
        let Some(w) = self.pair_wanted.as_mut().filter(|w| !w.asked) else {
            return;
        };
        let (id, l, r) = (w.id, w.left.clone(), w.right.clone());
        let (tx, check) = (self.pair_tx.clone(), Arc::clone(&self.place_check));
        let started = std::thread::Builder::new()
            .name("hdir-pair".into())
            .spawn(move || {
                // a check that panics still answers (as a failure)
                let mut guard = PairGuard {
                    tx,
                    id,
                    sent: false,
                };
                let answer = (id, check(&l), check(&r));
                guard.sent = true;
                let _ = guard.tx.send(answer);
            });
        match started {
            Ok(_) => {
                w.asked = true;
                self.pair_running += 1;
                if self.status.as_deref() == Some(place_wait_msg()) {
                    self.status = None; // it was queued, now it runs
                }
            }
            Err(e) => {
                self.pair_wanted = None;
                self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
            }
        }
    }

    /// The panels or the connections changed since `w` was chosen.
    fn pair_void(&self, w: &PairChoice) -> bool {
        let moved = |i: usize| {
            let (p, from) = (&self.panels[i], &w.from[i]);
            p.cwd != from.cwd && from.loading.as_ref() != Some(&p.cwd)
                || p.location.is_remote() != from.remote
                || p.location.is_archive() != from.archive
        };
        w.generation != self.connect_gen
            || self.trash_views.iter().any(Option::is_some)
            || moved(0)
            || moved(1)
    }

    /// Apply the finished check of the latest pair choice.
    fn tick_pair(&mut self) -> bool {
        let mut changed = false;
        while let Ok((id, left_ok, right_ok)) = self.pair_rx.try_recv() {
            self.pair_running = self.pair_running.saturating_sub(1);
            if self.pair_wanted.as_ref().is_some_and(|w| self.pair_void(w)) {
                self.cancel_pair();
                changed = true;
            }
            let Some(choice) = self.pair_wanted.take_if(|w| w.id == id) else {
                self.start_pair_check(); // a slot is free for a waiting choice
                continue; // an older choice: dropped
            };
            changed = true;
            if self.status.as_deref() == Some(place_wait_msg()) {
                self.status = None;
            }
            if left_ok && right_ok {
                self.go_local_dir(0, choice.left);
                self.go_local_dir(1, choice.right);
            } else {
                let bad: Vec<String> = [(left_ok, &choice.left), (right_ok, &choice.right)]
                    .iter()
                    .filter(|(ok, _)| !ok)
                    .map(|(_, p)| ui::tilde_path(p))
                    .collect();
                let shown = bad.join(", ");
                self.status = Some(crate::tr!(
                    "폴더를 열 수 없음: {shown}",
                    "Cannot open the folder: {shown}"
                ));
            }
        }
        changed
    }

    /// The pair "add" would add (left cwd, right cwd), or `None` with the
    /// reason in the status line: a side that is not a plain local folder,
    /// a path that is not UTF-8, or a pair already in the list.
    fn pair_candidate(&mut self) -> Option<(PathBuf, PathBuf)> {
        let plain = |app: &App, i: usize| {
            let p = &app.panels[i];
            !(p.location.is_remote() || p.location.is_archive() || app.trash_views[i].is_some())
        };
        if !plain(self, 0) || !plain(self, 1) {
            self.status = Some(pair_unsupported());
            return None;
        }
        let (left, right) = (self.panels[0].cwd.clone(), self.panels[1].cwd.clone());
        for p in [&left, &right] {
            if p.to_str().is_none() {
                let shown = one_line(&p.to_string_lossy());
                self.status = Some(crate::tr!(
                    "UTF-8이 아닌 경로는 즐겨찾기에 넣을 수 없음: {shown}",
                    "A path that is not UTF-8 cannot be a favorite: {shown}"
                ));
                return None;
            }
        }
        if self.favorites.contains_pair(&left, &right) {
            self.status = Some(crate::tr!(
                "이미 즐겨찾기에 있음: {}",
                "Already in favorites: {}",
                pair_text(&left, &right)
            ));
            return None;
        }
        Some((left, right))
    }

    /// `p`: add the current pair.
    fn add_favorite_pair(&mut self) {
        if let Some((l, r)) = self.pair_candidate() {
            self.add_favorite_pair_paths(&l, &r, None);
        }
    }

    /// Add the pair; `false` when it was already there.
    fn add_favorite_pair_paths(&mut self, left: &Path, right: &Path, label: Option<&str>) -> bool {
        let shown = pair_text(left, right);
        if !self.favorites.add_pair(left, right, label) {
            self.status = Some(crate::tr!(
                "이미 즐겨찾기에 있음: {shown}",
                "Already in favorites: {shown}"
            ));
            return false;
        }
        self.status = Some(crate::tr!(
            "즐겨찾기에 추가: {shown}",
            "Added to favorites: {shown}"
        ));
        self.save_favorites();
        true
    }

    /// `P`: ask for a label, then add the current pair (the refusals come
    /// before the question).
    fn ask_favorite_pair_label(&mut self, row: usize) {
        let Some((left, right)) = self.pair_candidate() else {
            self.menu = None;
            return;
        };
        self.menu = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("즐겨찾기 쌍 추가", "Add favorite pair"),
                crate::i18n::t(
                    "표시 이름 (비우면 경로):",
                    "Label (empty = show the paths):",
                ),
                "",
            ),
            PendingAction::FavoritePairAdd { left, right, row },
        ));
    }

    /// Delete the entry at menu row `row` and reopen the list there.
    fn delete_favorite(&mut self, row: usize) {
        let Some(e) = row.checked_sub(1).and_then(|i| self.favorites.remove(i)) else {
            return;
        };
        self.open_favorites(row.min(self.favorites.len()));
        let shown = match &e {
            crate::places::HotEntry::Dir { path, .. } => Some(ui::tilde_path(path)),
            crate::places::HotEntry::Pair { left, right, .. } => Some(pair_text(left, right)),
            crate::places::HotEntry::Separator => None,
        };
        self.status = Some(match shown {
            Some(shown) => crate::tr!(
                "즐겨찾기에서 지움: {shown}",
                "Removed from favorites: {shown}"
            ),
            None => crate::i18n::t("구분선을 지움", "Separator removed").to_string(),
        });
        self.save_favorites();
    }

    /// Write the favorites off the UI thread; only a failure is reported.
    fn save_favorites(&mut self) {
        let Some(dir) = self.config_dir.clone() else {
            self.status = Some(
                crate::i18n::t(
                    "설정 폴더를 알 수 없어 즐겨찾기를 저장하지 못함",
                    "Favorites not saved: config folder unknown",
                )
                .into(),
            );
            return;
        };
        if self.fav_saver.is_none() {
            let (tx, rx) = mpsc::channel::<(PathBuf, crate::places::Hotlist)>();
            let report = self.spawn_tx.clone();
            let pending = Arc::clone(&self.fav_pending);
            let backup = Arc::clone(&self.fav_backup);
            let started = std::thread::Builder::new()
                .name("hdir-favorites".into())
                .spawn(move || {
                    // one write at a time, always the newest list
                    while let Ok(mut job) = rx.recv() {
                        let mut taken = 1;
                        // an unreadable file is copied aside before the
                        // first save replaces it; no copy, no save
                        if backup.swap(false, Ordering::SeqCst) {
                            match crate::places::backup_broken(&job.0) {
                                Ok(to) => {
                                    let name = to
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default();
                                    let _ = report.send(crate::tr!(
                                        "즐겨찾기 파일을 읽지 못해 {name}으로 보관함",
                                        "favorites.toml could not be read; kept as {name}"
                                    ));
                                }
                                Err(e) => {
                                    backup.store(true, Ordering::SeqCst);
                                    let _ = report.send(crate::tr!(
                                        "즐겨찾기를 저장하지 않음: 읽지 못한 파일을 보관할 수 없음 ({e})",
                                        "Favorites not saved: the unreadable file could not be kept ({e})"
                                    ));
                                    pending.fetch_sub(taken, Ordering::SeqCst);
                                    continue;
                                }
                            }
                        }
                        // a few tries: on Windows a reader (an antivirus, a
                        // viewer) can briefly block replacing the file
                        let mut last: Result<usize, String> = Ok(0);
                        for attempt in 0..10 {
                            while let Ok(newer) = rx.try_recv() {
                                job = newer;
                                taken += 1;
                            }
                            last = crate::places::save_favorites(&job.0, &job.1);
                            // only an IO error is worth another try
                            if last.is_ok() {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(
                                20 << attempt.min(4),
                            ));
                        }
                        match last {
                            Ok(0) => {}
                            Ok(n) => {
                                let _ = report.send(crate::tr!(
                                    "UTF-8이 아닌 경로 {n}개는 저장하지 않음",
                                    "{n} paths that are not UTF-8 were not saved"
                                ));
                            }
                            Err(e) => {
                                let _ = report.send(crate::tr!(
                                    "즐겨찾기 저장 실패: {e}",
                                    "Favorites not saved: {e}"
                                ));
                            }
                        }
                        pending.fetch_sub(taken, Ordering::SeqCst);
                    }
                });
            match started {
                Ok(_) => self.fav_saver = Some(tx),
                Err(e) => {
                    self.status = Some(crate::tr!(
                        "즐겨찾기 저장 실패: {e}",
                        "Favorites not saved: {e}"
                    ));
                    return;
                }
            }
        }
        if let Some(tx) = &self.fav_saver {
            self.fav_pending.fetch_add(1, Ordering::SeqCst);
            if tx.send((dir, self.favorites.clone())).is_err() {
                self.fav_pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Wait (at most `max`) for favorites saves still in flight, before
    /// the program ends. `false` when some did not finish.
    pub fn flush_favorites(&self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        while self.fav_pending.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    /// Take the active panel to the local folder `dir`. A missing folder is
    /// reported and the panel stays where it is.
    fn go_to_place(&mut self, dir: PathBuf) {
        self.cancel_pair();
        let idx = self.active;
        if !self.panels[idx].location.is_remote() {
            // a local panel loads it on the loader and keeps its folder on error
            self.go_local_dir(idx, dir);
            return;
        }
        // leaving a server: check the folder first (on a worker: a stat can
        // hang on a dead mount), so a bad choice keeps the remote panel
        self.status = None;
        self.place_wanted = Some(PlaceChoice {
            panel: idx,
            generation: self.connect_gen,
            from: (
                self.panels[idx].cwd.clone(),
                self.panels[idx].loading.as_ref().map(|l| l.dir.clone()),
            ),
            dir,
        });
        self.check_place();
        if self.place_waits() {
            self.status = Some(place_wait_msg().into());
        }
    }

    /// Whether the latest choice still waits for a free check.
    fn place_waits(&self) -> bool {
        (self.place_wanted.as_ref()).is_some_and(|w| !self.place_asked.contains(&w.dir))
    }

    /// Ask about the latest choice on a worker, unless that is already under
    /// way or too many are; the answer arrives in `tick_place`.
    fn check_place(&mut self) {
        if !self.place_waits() || self.place_asked.len() >= PLACE_CHECKS {
            return;
        }
        let Some(dir) = self.place_wanted.as_ref().map(|w| w.dir.clone()) else {
            return;
        };
        let (tx, check) = (self.place_tx.clone(), Arc::clone(&self.place_check));
        let asked = dir.clone();
        let started = std::thread::Builder::new()
            .name("hdir-place".into())
            .spawn(move || {
                let ok = check(&asked);
                let _ = tx.send((asked, ok));
            });
        match started {
            Ok(_) => self.place_asked.push(dir),
            Err(e) => {
                self.place_wanted = None;
                self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
            }
        }
    }

    /// Alt+F10: the folders around the active panel's folder.
    fn open_tree(&mut self) {
        if self.active_panel().location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널의 디렉터리 트리는 아직 지원하지 않음",
                    "The directory tree is not available on remote panels yet",
                )
                .into(),
            );
            return;
        }
        self.status = None;
        self.invalidate_probe();
        self.stop_walk();
        self.stop_find();
        self.tree_gen += 1;
        // what an earlier tree still waits for is no longer wanted
        self.tree_queue.clear();
        self.tree_note = None;
        let mut tree = crate::tree::TreeView::new(&self.active_panel().cwd);
        self.track_history();
        // the folder it opens on is already highlighted in the tree
        let here = self.active_panel().cwd.clone();
        let recent: Vec<PathBuf> = self
            .history
            .paths()
            .into_iter()
            .filter(|p| *p != here)
            .take(TREE_RECENT)
            .collect();
        tree.set_places(&self.favorites.places(), &recent);
        let wanted = tree.wanted();
        self.tree = Some(tree);
        self.read_tree(wanted);
    }

    /// Alt+F7: ask what to find under the active panel's folder.
    fn open_find_files(&mut self) {
        if self.active_panel().location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 파일 찾기를 아직 지원하지 않음",
                    "Finding files is not available on remote panels yet",
                )
                .into(),
            );
            return;
        }
        self.status = None;
        self.dialog = Some((
            Dialog::input_optional(
                crate::i18n::t("파일 찾기", "Find files"),
                crate::i18n::t(
                    "이름 (; 로 여러 개, 비우면 모두):",
                    "Name (; for several, empty = all):",
                ),
                "",
            ),
            PendingAction::FindName,
        ));
    }

    /// Start the search worker and show its results page.
    fn start_search(&mut self, pattern: String, text: String) {
        if self.active_panel().location.is_remote() {
            return;
        }
        let root = self.active_panel().cwd.clone();
        let hidden = self.active_panel().show_hidden;
        let text = (!text.is_empty()).then_some(text);
        self.status = None;
        // the walker slots are the tree walks' too: a search that finds
        // them taken (a worker stuck on a dead mount) waits, and says so
        let slots = crate::search_view::Slots::new(Arc::clone(&self.walkers_live), TREE_WALKERS);
        self.search = Some(crate::search_view::SearchView::spawn(
            root, pattern, text, hidden, slots,
        ));
    }

    /// Ctrl+R: open the multi-rename form on the selected items (or the one
    /// under the cursor).
    fn open_multi_rename(&mut self) {
        if self.active_panel().location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 아직 지원하지 않음",
                    "Not supported on remote panels yet",
                )
                .into(),
            );
            return;
        }
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let (items, existing, cursor_name, cwd) = {
            let panel = self.active_panel();
            // the whole listing: a quick filter hides entries but keeps them
            // selected, and their names are taken
            let listing = if panel.all.is_empty() {
                &panel.entries
            } else {
                &panel.all
            };
            let real = |e: &&crate::panel::Entry| e.kind != EntryKind::Parent;
            let wanted: Vec<&crate::panel::Entry> = if panel.selected.is_empty() {
                panel.current().into_iter().filter(real).collect()
            } else {
                listing
                    .iter()
                    .filter(real)
                    .filter(|e| panel.selected.contains(&e.os_name))
                    .collect()
            };
            let items: Vec<crate::rename::Item> = wanted
                .iter()
                .map(|e| crate::rename::Item {
                    name: e.os_name.clone(),
                    is_dir: e.kind == EntryKind::Dir,
                })
                .collect();
            let existing: Vec<OsString> = listing
                .iter()
                .filter(real)
                .map(|e| e.os_name.clone())
                .collect();
            let cursor_name = panel
                .current()
                .filter(|e| e.kind != EntryKind::Parent)
                .map(|e| e.os_name.clone());
            (items, existing, cursor_name, panel.cwd.clone())
        };
        if items.is_empty() {
            self.status =
                Some(crate::i18n::t("이름을 바꿀 항목이 없음", "Nothing to rename").into());
            return;
        }
        self.status = None;
        self.rename = Some(crate::rename_view::RenameForm::new(
            self.active,
            cwd,
            items,
            existing,
            cursor_name,
        ));
    }

    fn handle_rename_key(&mut self, key: KeyEvent) {
        use crate::rename_view::FormEvent;
        let Some(form) = self.rename.as_mut() else {
            return;
        };
        match form.key(key) {
            FormEvent::None => {}
            FormEvent::Cancel => self.rename = None,
            FormEvent::Apply => {
                if self.busy() {
                    // keep the form: nothing typed is lost
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let Some(form) = self.rename.take() else {
                    return;
                };
                let (panel, dir) = (form.panel, form.dir.clone());
                let pairs = form.changes();
                let focus = form.cursor_target();
                let (d, p) = (dir.clone(), pairs.clone());
                self.task = Some(BgTask::spawn(
                    BgKind::MultiRename {
                        panel,
                        dir,
                        pairs,
                        focus,
                    },
                    move || {
                        let fold = crate::rename::Rules::default().fold_case;
                        BgResult::MultiRename(crate::rename::apply(&d, &p, fold))
                    },
                ));
                self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
            }
        }
    }

    /// Ctrl+K: the two files to compare (see [`App::compare_targets`]) open in
    /// the compare view; the diff itself runs on a worker.
    /// Ctrl+Y: compare the folders of the two panels; the walk runs on a
    /// worker and the results page fills in when it is done.
    fn open_dircmp(&mut self) {
        if self.panels.iter().any(|p| p.location.is_remote()) {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 아직 지원하지 않음",
                    "Not supported on remote panels yet",
                )
                .to_string(),
            );
            return;
        }
        if self.trash_views.iter().any(Option::is_some) {
            self.status = Some(
                crate::i18n::t(
                    "휴지통 보기에서는 쓸 수 없음",
                    "Not available in the trash view",
                )
                .to_string(),
            );
            return;
        }
        let opts = crate::dircmp_fs::Options {
            hidden: self.active_panel().show_hidden,
            ..crate::dircmp_fs::Options::default()
        };
        self.status = None;
        // paths as the panels hold them: never canonicalized
        self.dircmp = Some(crate::dircmp_view::DirCmpView::spawn(
            self.panels[0].cwd.clone(),
            self.panels[1].cwd.clone(),
            opts,
        ));
    }

    fn tick_dircmp(&mut self) -> bool {
        self.dircmp.as_mut().is_some_and(|v| v.poll())
    }

    fn handle_dircmp_key(&mut self, key: KeyEvent) {
        use crate::dircmp::{Category, Plan};
        let Some(action) = self.settings.keymap.lookup(Context::DirCompare, &key) else {
            return;
        };
        let Some(view) = self.dircmp.as_mut() else {
            return;
        };
        self.status = None;
        match action {
            Action::CursorUp => view.move_by(-1),
            Action::CursorDown => view.move_by(1),
            Action::PageUp => view.move_by(-view.page()),
            Action::PageDown => view.move_by(view.page()),
            Action::Home => view.home(),
            Action::End => view.end(),
            Action::DirToRight | Action::DirToLeft => {
                let plan = if action == Action::DirToRight {
                    Plan::ToRight
                } else {
                    Plan::ToLeft
                };
                if view.current().is_some() && !view.set_plan(plan) {
                    self.status = Some(
                        crate::i18n::t(
                            "그 항목은 그 방향으로 복사할 수 없음",
                            "That row cannot be copied that way",
                        )
                        .to_string(),
                    );
                }
            }
            Action::DirSkip => view.toggle_skip(),
            Action::DirClear => view.clear_plan(),
            Action::DirShowOnlyLeft => view.toggle_category(Category::OnlyLeft),
            Action::DirShowOnlyRight => view.toggle_category(Category::OnlyRight),
            Action::DirShowSame => view.toggle_category(Category::Same),
            Action::DirShowNewer => view.toggle_category(Category::Newer),
            Action::DirShowDiffer => view.toggle_category(Category::Different),
            Action::DirSubdirs => {
                view.opts.subdirs = !view.opts.subdirs;
                view.restart();
            }
            Action::DirContent => {
                view.opts.content = !view.opts.content;
                view.restart();
            }
            Action::ToggleHidden => {
                view.opts.hidden = !view.opts.hidden;
                view.restart();
            }
            Action::DirApply => self.confirm_dircmp_apply(),
            // the first Esc stops a running compare, the next closes
            Action::Cancel if view.running() => view.cancel(),
            // closing drops the view: its worker is told to stop
            Action::Cancel | Action::Quit => self.dircmp = None,
            _ => {}
        }
    }

    /// F5 / Enter in the folder compare: ask once, then copy as planned.
    fn confirm_dircmp_apply(&mut self) {
        let Some(view) = self.dircmp.as_ref() else {
            return;
        };
        if view.running() {
            self.status = Some(crate::i18n::t("비교 중", "Still comparing").to_string());
            return;
        }
        let batches = view.batches();
        if batches.is_empty() {
            self.status =
                Some(crate::i18n::t("복사할 항목이 없음", "Nothing planned to copy").to_string());
            return;
        }
        let sum = view.summary();
        let mut lines = Vec::new();
        if sum.to_right.items > 0 {
            lines.push(crate::tr!(
                "→ 오른쪽으로 {}개 ({})",
                "→ to the right: {} ({})",
                sum.to_right.items,
                ui::human_size(sum.to_right.bytes)
            ));
        }
        if sum.to_left.items > 0 {
            lines.push(crate::tr!(
                "← 왼쪽으로 {}개 ({})",
                "← to the left: {} ({})",
                sum.to_left.items,
                ui::human_size(sum.to_left.bytes)
            ));
        }
        let hidden = view.hidden_planned();
        if hidden > 0 {
            lines.push(crate::tr!(
                "숨긴 그룹의 {hidden}개는 복사하지 않음",
                "{hidden} in hidden groups are not copied"
            ));
        }
        lines.push(
            crate::i18n::t(
                "크기는 숨김·마운트된 폴더 안의 내용만큼 늘 수 있음",
                "Sizes may grow by hidden or mounted content inside folders",
            )
            .to_string(),
        );
        lines.push(String::new());
        lines.push(
            crate::i18n::t(
                "이미 있는 파일은 덮어쓸지 하나씩 묻습니다.",
                "Files that exist are asked about one by one.",
            )
            .to_string(),
        );
        lines.push(crate::i18n::t("삭제는 하지 않습니다.", "Nothing is deleted.").to_string());
        self.status = None;
        let (left, right) = (view.left.clone(), view.right.clone());
        self.dialog = Some((
            Dialog::confirm(crate::i18n::t("계획대로 복사", "Copy as planned"), lines),
            PendingAction::DirApply {
                left,
                right,
                batches,
            },
        ));
    }

    /// The confirmed plan runs as ONE copy job (progress, overwrite questions
    /// and cancel work as for F5); the page closes and both panels reload when
    /// it ends.
    fn start_dircmp_copy(
        &mut self,
        left: PathBuf,
        right: PathBuf,
        batches: Vec<crate::dircmp::Batch>,
    ) {
        // a full line keeps the page and its plan: nothing is thrown away
        if self.queue.is_full() {
            self.status = Some(line_full());
            return;
        }
        let at = |root: &Path, rel: &Path| {
            if rel.as_os_str().is_empty() {
                root.to_path_buf()
            } else {
                root.join(rel)
            }
        };
        let jobs: Vec<crate::job::CopyBatch> = batches
            .iter()
            .map(|b| {
                let (from, to) = if b.to_right {
                    (&left, &right)
                } else {
                    (&right, &left)
                };
                let src_dir = at(from, &b.src_parent);
                let dest_dir = at(to, &b.dest_parent);
                let checks = b
                    .seen
                    .iter()
                    .zip(&b.names)
                    .map(|((src, dst), name)| crate::job::Check {
                        src: crate::job::Seen::of(src),
                        // where the copy lands: on the file it replaces, as
                        // that side spells it, else under the source's name
                        dst: dst
                            .as_ref()
                            .map_or_else(|| dest_dir.join(name), |d| to.join(&d.rel)),
                        dst_seen: dst.as_ref().map(crate::job::Seen::of),
                        landing: dest_dir.join(name),
                    })
                    .collect();
                crate::job::CopyBatch {
                    sources: b.names.iter().map(|n| src_dir.join(n)).collect(),
                    dest_dir,
                    checks,
                }
            })
            .collect();
        self.dircmp = None;
        self.status = None;
        let (from, to) = (
            left.to_string_lossy().into_owned(),
            right.to_string_lossy().into_owned(),
        );
        // the user's selection is not this job's to clear: no folder is "the
        // source folder", so nothing matches
        let plan = Plan::new(
            tasks::Kind::Sync,
            from,
            to,
            vec![left, right],
            What::Batches(jobs),
            JobKind::Copy,
        );
        self.enqueue(plan.without_source_folder());
    }

    fn open_compare(&mut self) {
        match self.compare_targets() {
            Ok((left, right)) => {
                self.status = None;
                self.compare = Some(crate::compare_view::CompareView::spawn(left, right));
            }
            Err(msg) => self.status = Some(msg),
        }
    }

    /// Exactly two files selected in the active panel, else the cursor files
    /// of both panels. Returned in panel order (left panel's file first).
    /// Only entry kinds are looked at here; the worker checks the files.
    fn compare_targets(&self) -> Result<(PathBuf, PathBuf), String> {
        let not_file = || {
            crate::i18n::t(
                "비교는 일반 파일끼리만 가능함",
                "Only regular files can be compared",
            )
            .to_string()
        };
        let remote = || {
            crate::i18n::t(
                "원격 패널에서는 아직 지원하지 않음",
                "Not supported on remote panels yet",
            )
            .to_string()
        };
        let regular = |e: &crate::panel::Entry| {
            matches!(
                e.kind,
                EntryKind::File
                    | EntryKind::Symlink {
                        target_is_dir: false
                    }
            )
        };
        let active = self.active_panel();
        if active.location.is_remote() {
            return Err(remote());
        }
        if self.trash_views[self.active].is_some() {
            return Err(not_file());
        }
        if active.selected.len() == 2 {
            // listing order, not the set's: the left/right order is stable
            let listing = if active.all.is_empty() {
                &active.entries
            } else {
                &active.all
            };
            // `..` in the selection is a folder, not a stale name
            if listing
                .iter()
                .any(|e| e.kind == EntryKind::Parent && active.selected.contains(&e.os_name))
            {
                return Err(not_file());
            }
            let picked: Vec<&crate::panel::Entry> = listing
                .iter()
                .filter(|e| e.kind != EntryKind::Parent && active.selected.contains(&e.os_name))
                .collect();
            if picked.len() != 2 {
                // the selection names files that are no longer listed
                return Err(crate::i18n::t(
                    "선택한 항목이 목록에 없음. 목록을 다시 읽으세요",
                    "A selected item is no longer listed; reload the panel",
                )
                .to_string());
            }
            if !picked.iter().all(|e| regular(e)) {
                return Err(not_file());
            }
            return Ok((
                active.cwd.join(&picked[0].os_name),
                active.cwd.join(&picked[1].os_name),
            ));
        }
        let other_idx = 1 - self.active;
        let other = &self.panels[other_idx];
        if other.location.is_remote() {
            return Err(remote());
        }
        if self.trash_views[other_idx].is_some() {
            return Err(not_file());
        }
        let (Some(mine), Some(theirs)) = (active.current(), other.current()) else {
            return Err(not_file());
        };
        if !regular(mine) || !regular(theirs) {
            return Err(not_file());
        }
        let (a, b) = (
            active.cwd.join(&mine.os_name),
            other.cwd.join(&theirs.os_name),
        );
        Ok(if self.active == 0 { (a, b) } else { (b, a) })
    }

    fn tick_compare(&mut self) -> bool {
        self.compare.as_mut().is_some_and(|c| c.poll())
    }

    fn handle_compare_key(&mut self, key: KeyEvent) {
        let Some(action) = self.settings.keymap.lookup(Context::Compare, &key) else {
            return;
        };
        let Some(view) = self.compare.as_mut() else {
            return;
        };
        match action {
            Action::CursorUp => view.scroll_by(-1),
            Action::CursorDown => view.scroll_by(1),
            Action::PageUp => view.scroll_by(-view.page()),
            Action::PageDown => view.scroll_by(view.page()),
            Action::Home => view.home(),
            Action::End => view.end(),
            Action::NextHunk => {
                view.next_hunk();
            }
            Action::PrevHunk => {
                view.prev_hunk();
            }
            Action::ToggleEqual => view.toggle_equal(),
            // closing drops the receiver: a running compare's result is ignored
            Action::Cancel | Action::Quit => self.compare = None,
            _ => {}
        }
    }

    fn tick_search(&mut self) -> bool {
        self.search.as_mut().is_some_and(|s| s.poll())
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        let Some(action) = self.settings.keymap.lookup(Context::Search, &key) else {
            return;
        };
        let page = self.page_height.max(1) as isize;
        let Some(view) = self.search.as_mut() else {
            return;
        };
        match action {
            Action::CursorUp => view.move_by(-1),
            Action::CursorDown => view.move_by(1),
            Action::PageUp => view.move_by(-page),
            Action::PageDown => view.move_by(page),
            Action::Home => view.home(),
            Action::End => view.end(),
            Action::Cancel if view.running() => view.cancel(),
            Action::Cancel => self.search = None,
            Action::Enter => {
                let Some(hit) = view.current() else {
                    return;
                };
                let path = view.path_of(hit);
                self.search = None;
                if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
                    self.go_local_dir_focus(
                        self.active,
                        dir.to_path_buf(),
                        Some(name.to_os_string()),
                    );
                }
            }
            Action::View | Action::Edit => {
                let Some(hit) = view.current().filter(|h| !h.is_dir) else {
                    return;
                };
                let path = view.path_of(hit);
                if action == Action::View {
                    self.view_path(path);
                } else {
                    self.queue_edit(&path);
                }
            }
            _ => {}
        }
    }

    /// Queue these tree folders; at most [`TREE_READERS`] are read at
    /// once and results arrive in `tick_tree`.
    fn read_tree(&mut self, dirs: Vec<PathBuf>) {
        self.tree_queue.extend(dirs);
        self.pump_tree();
    }

    fn pump_tree(&mut self) {
        let hidden = self.active_panel().show_hidden;
        while self.tree_running < TREE_READERS {
            let Some(dir) = self.tree_queue.pop_front() else {
                return;
            };
            let (tx, generation) = (self.tree_tx.clone(), self.tree_gen);
            let read = Arc::clone(&self.tree_reader);
            let at = dir.clone();
            let started = std::thread::Builder::new()
                .name("hdir-tree".into())
                .spawn(move || {
                    let r = read(&at, hidden);
                    let _ = tx.send((generation, at, r));
                });
            match started {
                Ok(_) => self.tree_running += 1,
                Err(e) => {
                    if let Some(t) = self.tree.as_mut() {
                        t.loaded(&dir, Err(e.to_string()));
                    }
                }
            }
        }
    }

    /// The query or the scope changed: stop the old whole-disk search and
    /// plan the new one after the debounce (never for an empty query).
    fn schedule_find(&mut self) {
        self.stop_find();
        let wanted = self.tree.as_ref().is_some_and(|t| {
            t.search_scope() == crate::tree::Scope::All && t.search_folded().is_some()
        });
        if wanted {
            let now = (self.clock)();
            self.find_due = Some((now + self.tree_find_debounce, now));
        }
    }

    /// Start due whole-disk searches and apply what they found, a bounded
    /// amount per tick.
    fn tick_find(&mut self) -> bool {
        let mut changed = false;
        if let Some((due, since)) = self.find_due {
            let now = (self.clock)();
            // a clock set back counts as elapsed: it must not hold the search
            if now >= due || now < since {
                let before = self.tree_note.clone();
                if self.start_find() {
                    self.find_due = None;
                    changed = true;
                } else {
                    // too many workers alive: tried again next tick, and the
                    // screen only changed if the message did
                    changed |= self.tree_note != before;
                }
            }
        }
        let (Some(f), Some(tree)) = (self.tree_find.as_mut(), self.tree.as_mut()) else {
            return changed;
        };
        if f.done {
            return changed;
        }
        for _ in 0..TREE_FIND_BATCHES {
            match f.rx.try_recv() {
                Ok((generation, id, _)) if generation != f.generation || id != f.id => {}
                Ok((_, _, FindMsg::Batch(b))) => {
                    tree.search_found_push(b.hits);
                    changed = true;
                }
                Ok((_, _, FindMsg::Done(sum))) => {
                    f.done = true;
                    f.capped = sum.capped;
                    f.scanned = sum.scanned;
                    f.errors = sum.errors;
                    changed = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    // the worker died without saying it was done
                    f.done = true;
                    f.failed = true;
                    changed = true;
                    break;
                }
            }
        }
        if !f.done {
            // the totals the walkers keep: no message per step
            let seen = (
                f.counts.scanned.load(Ordering::Relaxed),
                f.counts.errors.load(Ordering::Relaxed),
            );
            if seen != (f.scanned, f.errors) {
                (f.scanned, f.errors) = seen;
                changed = true;
            }
        }
        let reads = tree.take_reads();
        self.read_tree(reads);
        changed
    }

    /// Start the whole-disk search of the query now. False when it has to
    /// wait for a worker that is still alive.
    fn start_find(&mut self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        let Some(tree) = self.tree.as_ref() else {
            return true;
        };
        let Some(folded) = tree.search_folded().map(str::to_string) else {
            return true;
        };
        if self.walkers_live.load(SeqCst) >= TREE_WALKERS {
            self.tree_note = Some(
                crate::i18n::t(
                    "이전 탐색이 아직 끝나지 않아 잠시 기다림",
                    "An earlier walk is still running; waiting",
                )
                .into(),
            );
            return false;
        }
        self.tree_find_id += 1;
        let (id, generation) = (self.tree_find_id, self.tree_gen);
        let (tx, rx) = mpsc::sync_channel(TREE_FIND_QUEUE);
        let cancel = Arc::new(AtomicBool::new(false));
        let guard = WalkerGuard(Arc::clone(&self.walkers_live));
        self.walkers_live.fetch_add(1, SeqCst);
        let env = (
            Arc::clone(&self.tree_device),
            Arc::clone(&cancel),
            self.active_panel().show_hidden,
            self.tree_find_cap,
            tree.start.clone(),
        );
        let counts = Arc::new(crate::tree::FindCounts::default());
        let env_counts = Arc::clone(&counts);
        let started = std::thread::Builder::new()
            .name("hdir-tree-find".into())
            .spawn(move || {
                let _guard = guard;
                let (device, cancel, hidden, cap, home) = env;
                let env = crate::tree::FindEnv {
                    hidden,
                    device,
                    cancel,
                    folded,
                    home,
                    cap,
                    alias: Arc::new(crate::tree::volume_alias),
                    threads: crate::pwalk::MAX_THREADS,
                    counts: env_counts,
                };
                let sender = tx.clone();
                let sum = crate::tree::find(
                    &env,
                    Arc::new(move |batch| {
                        sender.send((generation, id, FindMsg::Batch(batch))).is_ok()
                    }),
                );
                let _ = tx.send((generation, id, FindMsg::Done(sum)));
            });
        if let Err(e) = started {
            self.tree_note = Some(crate::tr!("찾지 못함: {e}", "Cannot search: {e}"));
            return true;
        }
        self.tree_note = None;
        self.tree_find = Some(TreeFind {
            id,
            generation,
            cancel,
            rx,
            counts,
            scanned: 0,
            errors: 0,
            done: false,
            capped: false,
            failed: false,
        });
        true
    }

    /// Stop the whole-disk search and what waits to start one. The worker is
    /// only told (never joined); its channel is dropped, so what it still
    /// sends goes nowhere.
    fn stop_find(&mut self) {
        self.find_due = None;
        if let Some(f) = self.tree_find.take() {
            f.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Close the tree: what it still reads or waits for is dropped, and
    /// listings still on their way are void.
    fn close_tree(&mut self) {
        self.stop_walk();
        self.stop_find();
        self.tree = None;
        self.tree_gen += 1;
        self.tree_queue.clear();
        self.tree_note = None;
    }

    /// `*`: open every folder below `root` on one worker. A worker is never
    /// joined: stopping only raises its flag and forgets its channel, so
    /// one stuck in a read of a dead mount costs nothing but its thread,
    /// and those are counted.
    fn start_walk(&mut self, root: PathBuf) {
        use std::sync::atomic::Ordering::SeqCst;
        // checked first: a refused `*` leaves a running walk alone
        if self.walkers_live.load(SeqCst) >= TREE_WALKERS {
            self.tree_note = Some(
                crate::i18n::t(
                    "이전 펼치기가 아직 끝나지 않음 (읽는 중인 폴더가 응답하지 않을 수 있음)",
                    "The earlier expand is still running (a folder may not be answering)",
                )
                .into(),
            );
            return;
        }
        self.stop_walk();
        self.tree_walk_id += 1;
        let (id, generation) = (self.tree_walk_id, self.tree_gen);
        // bounded: a worker ahead of the UI waits, and a dropped receiver frees it
        let (tx, rx) = mpsc::sync_channel(TREE_WALK_QUEUE);
        let cancel = Arc::new(AtomicBool::new(false));
        let guard = WalkerGuard(Arc::clone(&self.walkers_live));
        self.walkers_live.fetch_add(1, SeqCst);
        let env = (
            Arc::clone(&self.tree_reader),
            Arc::clone(&self.tree_device),
            Arc::clone(&cancel),
            self.active_panel().show_hidden,
            self.tree_walk_cap,
            self.tree
                .as_ref()
                .map(|t| t.start.clone())
                .unwrap_or_default(),
            self.tree_walk_listed_cap,
        );
        let at = root.clone();
        let started = std::thread::Builder::new()
            .name("hdir-tree-walk".into())
            .spawn(move || {
                let _guard = guard;
                let (reader, device, cancel, hidden, cap, home, listed) = env;
                let env = crate::tree::WalkEnv {
                    hidden,
                    reader: &*reader,
                    device: &*device,
                    cancel: &cancel,
                    cap,
                    home: &home,
                    alias: &crate::tree::volume_alias,
                    max_listed: listed,
                };
                let sum = crate::tree::walk(&at, &env, &mut |batch| {
                    tx.send((generation, id, WalkMsg::Batch(batch))).is_ok()
                });
                let _ = tx.send((generation, id, WalkMsg::Done(sum)));
            });
        if let Err(e) = started {
            // the closure (and its guard) was dropped with the error
            self.tree_note = Some(crate::tr!("펼치지 못함: {e}", "Cannot expand: {e}"));
            return;
        }
        if let Some(t) = self.tree.as_mut() {
            t.walk_begin();
        }
        self.tree_note = None;
        self.tree_walk = Some(TreeWalk {
            id,
            generation,
            root,
            cancel,
            rx,
            folders: 0,
        });
    }

    /// Stop the walk, if any: its worker is told to end, what it already
    /// sent and what it will send is dropped. The number of folders it had
    /// opened.
    fn stop_walk(&mut self) -> Option<usize> {
        let walk = self.tree_walk.take()?;
        walk.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.tree.as_mut() {
            t.walk_end();
        }
        Some(walk.folders)
    }

    /// Apply what the walk found, a bounded amount per tick.
    fn tick_walk(&mut self) -> bool {
        let Some(walk) = self.tree_walk.as_mut() else {
            return false;
        };
        let Some(tree) = self.tree.as_mut() else {
            return false;
        };
        let mut changed = false;
        let mut finished = None;
        let mut failed = false;
        let mut applied = 0;
        while applied < TREE_WALK_FOLDERS {
            match walk.rx.try_recv() {
                Ok((generation, id, _)) if generation != walk.generation || id != walk.id => {}
                Ok((_, _, WalkMsg::Batch(batch))) => {
                    let n = tree.walk_apply(batch);
                    walk.folders += n;
                    // an empty (all closed) batch still counts, or it never ends
                    applied += n.max(1);
                    changed = true;
                }
                Ok((_, _, WalkMsg::Done(sum))) => {
                    finished = Some(sum);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                // the worker died without saying so
                Err(TryRecvError::Disconnected) => {
                    failed = true;
                    finished = Some(crate::tree::WalkSummary::default());
                    break;
                }
            }
        }
        if let Some(sum) = finished {
            let n = walk.folders;
            let cap = self.tree_walk_cap;
            tree.walk_end();
            self.tree_walk = None;
            self.tree_note = Some(if failed {
                crate::tr!(
                    "펼치기가 도중에 멈춤 ({n}개 폴더를 펼침)",
                    "The walk ended unexpectedly ({n} folders expanded)"
                )
            } else if sum.capped && sum.listed_limit {
                let cap = self.tree_walk_listed_cap;
                crate::tr!(
                    "{n}개에서 멈춤 (나열한 하위 폴더 최대 {cap}개), 나머지는 닫힌 채로 둠",
                    "Stopped at {n} folders (limit {cap} subfolders listed); the rest stay closed"
                )
            } else if sum.capped {
                crate::tr!(
                    "{n}개에서 멈춤 (최대 {cap}개), 나머지는 닫힌 채로 둠",
                    "Stopped at {n} folders (limit {cap}); the rest stay closed"
                )
            } else {
                crate::tr!("{n}개 폴더를 펼침", "Expanded {n} folders")
            });
            changed = true;
        }
        changed
    }

    fn tick_tree(&mut self) -> bool {
        let mut changed = self.tick_walk() | self.tick_find();
        while let Ok((generation, dir, result)) = self.tree_rx.try_recv() {
            self.tree_running = self.tree_running.saturating_sub(1);
            if generation != self.tree_gen {
                continue;
            }
            // a folder closed (or forgotten by collapse-all) while it was
            // being read is not listed
            if let Some(t) = self.tree.as_mut().filter(|t| t.is_expanded(&dir)) {
                t.loaded(&dir, result);
                changed = true;
            }
        }
        self.pump_tree();
        // rows came or went: the search sees them, once per tick
        if changed && let Some(t) = self.tree.as_mut().filter(|t| t.search_active()) {
            t.search_refresh();
        }
        changed
    }

    /// A key while the tree's search line is open: Esc, Enter, Up and Down
    /// are the search's; everything else, `*` `+` `/` and the vim letters
    /// included, is text.
    fn handle_tree_search_key(&mut self, key: KeyEvent) {
        self.tree_note = None;
        // the key that closes the tree (Alt+F10) ends the search like Esc
        let closer = key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL)
            && self.settings.keymap.lookup(Context::Tree, &key) == Some(Action::Cancel);
        let Some(tree) = self.tree.as_mut() else {
            return;
        };
        let mut again = false;
        let mut start_now = false;
        match key.code {
            KeyCode::Esc => {
                tree.search_cancel();
                self.end_search();
            }
            _ if closer => {
                tree.search_cancel();
                self.end_search();
            }
            KeyCode::Enter => {
                // no result for this query yet, and the walk is coming or
                // running: the search stays open (and starts now)
                let waiting = tree.search_scope() == crate::tree::Scope::All
                    && tree.search_folded().is_some()
                    && tree.search_status().1 == 0
                    && (self.find_due.is_some()
                        || self.tree_find.as_ref().is_some_and(|f| !f.done));
                if waiting {
                    start_now = self.find_due.is_some();
                } else {
                    tree.search_accept();
                    self.stop_find();
                }
            }
            KeyCode::Up => tree.search_step(-1),
            KeyCode::Down => tree.search_step(1),
            KeyCode::Tab => {
                tree.search_toggle_scope();
                again = true;
            }
            _ => {
                again = tree.search_edit(|text, caret| {
                    dialog::input_key(text, caret, key);
                });
            }
        }
        if again {
            self.schedule_find();
        }
        if start_now {
            self.find_due = None;
            if !self.start_find() {
                // a worker is still alive: it starts as soon as one is gone
                let now = (self.clock)();
                self.find_due = Some((now, now));
            }
        }
        // matches that needed folders opened: read them
        if let Some(tree) = self.tree.as_mut() {
            let reads = tree.take_reads();
            self.read_tree(reads);
        }
    }

    /// The search ended without keeping its place: whatever it still
    /// walks or waits to read is dropped.
    fn end_search(&mut self) {
        self.stop_find();
        if let Some(t) = self.tree.as_ref() {
            self.tree_queue.retain(|p| t.is_expanded(p));
        }
    }

    fn handle_tree_key(&mut self, key: KeyEvent) {
        if self.tree.as_ref().is_some_and(|t| t.search_active()) {
            self.handle_tree_search_key(key);
            return;
        }
        let Some(action) = self.settings.keymap.lookup(Context::Tree, &key) else {
            return;
        };
        self.tree_note = None;
        let page = self.page_height.max(1) as isize;
        let Some(tree) = self.tree.as_mut() else {
            return;
        };
        match action {
            Action::CursorUp => tree.move_by(-1),
            Action::CursorDown => tree.move_by(1),
            Action::PageUp => tree.move_by(-page),
            Action::PageDown => tree.move_by(page),
            Action::Home => tree.home(),
            Action::End => tree.end(),
            Action::Expand => {
                let wanted = tree.expand();
                self.read_tree(wanted);
            }
            Action::Collapse => tree.collapse(),
            Action::Search => tree.search_open(),
            Action::ExpandAll => match tree.all_target() {
                Some(dir) => self.start_walk(dir),
                None => self.tree_note = Some(Self::all_needs_a_folder()),
            },
            Action::CollapseAll => match tree.collapse_all() {
                Some(dir) => {
                    // reads of the forgotten folders are no longer wanted
                    self.tree_queue.retain(|p| !p.starts_with(&dir));
                    if self
                        .tree_walk
                        .as_ref()
                        .is_some_and(|w| w.root.starts_with(&dir))
                    {
                        self.stop_walk();
                    }
                }
                None => self.tree_note = Some(Self::all_needs_a_folder()),
            },
            Action::Enter => {
                let dir = tree.shown();
                self.close_tree();
                // the loader reads it; a folder that is gone or locked
                // leaves the panel where it was, with the reason
                self.go_local_dir(self.active, dir);
            }
            // the first Esc stops what is running, the next one closes
            Action::Cancel => match self.stop_walk() {
                Some(n) => {
                    self.tree_note = Some(crate::tr!(
                        "펼치기를 멈춤 ({n}개 폴더를 펼침)",
                        "Stopped ({n} folders expanded)"
                    ));
                }
                None => self.close_tree(),
            },
            _ => {}
        }
    }

    fn all_needs_a_folder() -> String {
        crate::i18n::t(
            "폴더에서만 쓸 수 있음 (즐겨찾기·최근 행과 링크는 제외)",
            "Works on a folder only (not favorites, recent rows or links)",
        )
        .into()
    }

    /// Apply finished folder checks from [`App::go_to_place`].
    fn tick_place(&mut self) -> bool {
        let mut changed = false;
        while let Ok((dir, ok)) = self.place_rx.try_recv() {
            self.place_asked.retain(|d| *d != dir);
            // a reconnect, a switch or another folder meanwhile: drop it
            let void = |w: &PlaceChoice| {
                let p = &self.panels[w.panel];
                let moved = p.cwd != w.from.0 && w.from.1.as_ref() != Some(&p.cwd);
                w.generation != self.connect_gen || !p.location.is_remote() || moved
            };
            if self.place_wanted.as_ref().is_some_and(void) {
                self.place_wanted = None;
            }
            let chosen = self.place_wanted.take_if(|w| w.dir == dir);
            let before = self.status.clone();
            self.check_place();
            changed |= self.status != before;
            if !self.place_waits()
                && !self.pair_waits()
                && self.status.as_deref() == Some(place_wait_msg())
            {
                self.status = None;
                changed = true;
            }
            let Some(choice) = chosen else {
                continue;
            };
            changed = true;
            if ok {
                self.go_local_dir(choice.panel, dir);
            } else {
                let shown = ui::tilde_path(&dir);
                self.status = Some(crate::tr!(
                    "폴더를 열 수 없음: {shown}",
                    "Cannot open the folder: {shown}"
                ));
            }
        }
        changed
    }

    fn open_theme_menu(&mut self) {
        let mut names: Vec<String> = theme::builtin_names()
            .iter()
            .map(|n| n.to_string())
            .collect();
        for t in &self.settings.user_themes {
            if !names.contains(&t.name) {
                names.push(t.name.clone());
            }
        }
        let current = self.settings.config.theme.name_for(self.mode);
        let cursor = names.iter().position(|n| n == current).unwrap_or(0);
        self.menu = Some(OpenMenu {
            menu: Menu::new(
                &crate::tr!("테마 선택 ({})", "Choose theme ({})", self.mode.key()),
                names.clone(),
                cursor,
            ),
            kind: MenuKind::Theme(names),
        });
    }

    fn preview_theme(&mut self, name: &str) {
        let (t, _) = theme::resolve(name, &self.settings.user_themes);
        self.theme = if self.truecolor { t } else { t.to_256() };
    }

    /// Adopt `name` for the current mode and write it to config.toml.
    fn commit_theme(&mut self, name: &str) {
        if self.task.is_some() {
            // Leave the picker's preview and keep the saved choice.
            self.apply_theme();
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let (t, _) = theme::resolve(name, &self.settings.user_themes);
        match self.mode {
            Mode::Classic => {
                self.settings.config.theme.classic = name.to_string();
                self.settings.classic = t;
            }
            Mode::Dev => {
                self.settings.config.theme.dev = name.to_string();
                self.settings.dev = t;
            }
        }
        self.apply_theme();
        let Some(dir) = self.config_dir.clone() else {
            self.status = Some(
                crate::i18n::t(
                    "테마 저장 실패: 설정 디렉터리를 알 수 없음",
                    "Theme save failed: config directory unknown",
                )
                .into(),
            );
            return;
        };
        let (mode, owned) = (self.mode, name.to_string());
        self.task = Some(BgTask::spawn(
            BgKind::ThemeSave {
                mode,
                name: owned.clone(),
            },
            move || BgResult::ThemeSaved(config::save_theme(&dir, mode, &owned)),
        ));
        self.status = Some(crate::i18n::t("테마 저장 중…", "Saving theme…").into());
    }

    fn handle_menu_key(&mut self, key: KeyEvent) {
        let in_favorites = matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::Favorites)
        );
        if in_favorites
            && let KeyCode::Char(c @ '1'..='9') = key.code
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.favorites_digit(c as usize - '0' as usize);
            return;
        }
        let Some(action) = self.settings.keymap.lookup(Context::Menu, &key) else {
            return;
        };
        if in_favorites {
            let row = self.menu.as_ref().map_or(0, |m| m.menu.cursor);
            if self.favorites_menu_action(action, row) {
                return;
            }
        }
        let Some(open) = self.menu.as_mut() else {
            return;
        };
        let event = open.menu.apply(action);
        let theme_names = match &open.kind {
            MenuKind::Theme(names) => Some(names.clone()),
            MenuKind::Main => None,
            MenuKind::Favorites => {
                match event {
                    MenuEvent::Chosen(0) => {
                        self.menu = None;
                        self.add_favorite();
                    }
                    MenuEvent::Chosen(i) => {
                        let entry = self.favorites.entries().get(i - 1).cloned();
                        self.menu = None;
                        if let Some(e) = entry {
                            self.go_to_entry(e);
                        }
                    }
                    MenuEvent::Delete(i) if i > 0 => self.delete_favorite(i),
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::Sort => {
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        if let Some(&key) = crate::panel::SortKey::ALL.get(i) {
                            let now = self.active_panel().sort;
                            let reverse = key == now.key && !now.reverse;
                            let a = self.active;
                            let sort = crate::panel::Sort { key, reverse };
                            self.panels[a].set_sort(sort);
                            // its later listings are sorted on the loader
                            self.loader.set_sort(a, sort);
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::History(paths) => {
                let paths = paths.clone();
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        if let Some(p) = paths.get(i) {
                            self.go_to_place(p.clone());
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::Location {
                panel,
                drives,
                servers,
            } => {
                let (panel, drives, servers) = (*panel, drives.clone(), servers.clone());
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        let n = i.checked_sub(1);
                        if let Some(root) = n.and_then(|n| drives.get(n)) {
                            self.go_local_dir(panel, root.clone());
                        } else {
                            match n.and_then(|n| servers.get(n - drives.len())) {
                                None => self.switch_local(panel),
                                Some(sv) => self.connect_server(panel, sv.clone(), None),
                            }
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::OpenWith {
                path,
                choices,
                session,
            } => {
                let (path, choices, session) = (path.clone(), choices.clone(), session.clone());
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        if let Some(c) = choices.get(i) {
                            self.run_choice(c, path, session);
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
        };
        match (event, theme_names) {
            (MenuEvent::Moved, Some(names)) => {
                let cursor = self.menu.as_ref().map_or(0, |m| m.menu.cursor);
                if let Some(n) = names.get(cursor) {
                    self.preview_theme(n);
                }
            }
            (MenuEvent::Cancelled, kind) => {
                self.menu = None;
                if kind.is_some() {
                    self.apply_theme();
                }
            }
            (MenuEvent::Chosen(i), Some(names)) => {
                self.menu = None;
                if let Some(n) = names.get(i) {
                    self.commit_theme(n);
                }
            }
            (MenuEvent::Chosen(i), None) => {
                self.menu = None;
                match i {
                    MENU_THEME => self.open_theme_menu(),
                    MENU_HIDDEN => self.panel_action(Action::ToggleHidden),
                    MENU_KEYS => self.open_key_settings(),
                    MENU_RELOAD => self.reload_config(),
                    MENU_WARNINGS => self.open_warnings(),
                    MENU_OPEN_WITH => self.panel_action(Action::OpenWith),
                    MENU_FAVORITES => self.panel_action(Action::Favorites),
                    MENU_HISTORY => self.panel_action(Action::History),
                    MENU_TREE => self.panel_action(Action::Tree),
                    MENU_SORT => self.open_sort(),
                    MENU_FIND => self.panel_action(Action::FindFiles),
                    MENU_RENAME => self.panel_action(Action::MultiRename),
                    MENU_COMPARE => self.panel_action(Action::CompareFiles),
                    MENU_DIRCMP => self.panel_action(Action::CompareDirs),
                    MENU_QUICK => self.panel_action(Action::QuickView),
                    MENU_COLUMNS => self.panel_action(Action::CycleColumns),
                    MENU_JOBS => self.panel_action(Action::JobList),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn handle_screen_key(&mut self, key: KeyEvent) {
        let Some(action) = self.settings.keymap.lookup(Context::Viewer, &key) else {
            return;
        };
        if self.screen.as_mut().is_some_and(|s| s.apply(action)) {
            self.screen = None;
        }
    }

    /// Switch layout mode; the theme follows the per-mode setting.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        // Dev always previews; coming back to Classic starts without it.
        self.quick_view = false;
        self.apply_theme();
    }

    /// Decide whether the lists show icons for the current `icons` setting.
    /// `auto` reads Windows Terminal's settings file, so this is only for
    /// startup (before the first draw); a reload resolves it on the
    /// background runner and carries the result.
    fn apply_icons(&mut self) {
        self.icons_on = (self.icons_resolve)(self.settings.icons);
    }

    /// The config's `lang`, or the startup language when it has none.
    fn apply_lang(&self) {
        crate::i18n::set_lang(self.settings.lang.unwrap_or(self.base_lang));
    }

    fn apply_theme(&mut self) {
        let base = self.settings.theme_for(self.mode);
        self.theme = if self.truecolor {
            base.clone()
        } else {
            base.to_256()
        };
    }

    pub fn active_panel(&self) -> &Panel {
        &self.panels[self.active]
    }

    pub fn active_panel_mut(&mut self) -> &mut Panel {
        &mut self.panels[self.active]
    }

    pub fn other_panel(&self) -> &Panel {
        &self.panels[1 - self.active]
    }

    /// Selected names (sorted) in the active panel, else the current entry
    /// unless it is the `..` entry.
    pub fn selected_or_current(&self) -> Vec<OsString> {
        let panel = self.active_panel();
        if !panel.selected.is_empty() {
            let mut names: Vec<OsString> = panel.selected.iter().cloned().collect();
            names.sort();
            return names;
        }
        match panel.current() {
            Some(e) if e.kind != EntryKind::Parent => vec![e.os_name.clone()],
            _ => Vec::new(),
        }
    }

    /// Handle a terminal event; returns true when the screen needs a redraw.
    pub fn handle_event(&mut self, event: Event) -> bool {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                self.handle_key(key);
                true
            }
            Event::Resize(..) => true,
            _ => false,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        self.sync_filter();
        self.handle_key_inner(key);
        self.sync_filter();
        self.track_history();
        // Any overlay opened by this key supersedes a pending text probe.
        if self.dialog.is_some()
            || self.screen.is_some()
            || self.viewer.is_some()
            || self.menu.is_some()
            || self.search.is_some()
            || self.compare.is_some()
            || self.dircmp.is_some()
            || self.rename.is_some()
        {
            self.invalidate_probe();
        }
    }

    fn handle_key_inner(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if self.dialog.is_none() {
            self.ask_fresh = None;
        }
        if self.cmdline.is_some() {
            self.handle_cmdline_key(key);
            return;
        }
        if self.filter_input.is_some() {
            self.handle_filter_key(key);
            return;
        }
        if self.dialog.is_some() {
            self.handle_dialog_key(key);
            return;
        }
        if self.job_list.is_some() {
            self.handle_job_list_key(key);
            return;
        }
        if self.props.open.is_some() {
            let toggle =
                self.settings.keymap.lookup(Context::Panel, &key) == Some(Action::Properties);
            self.props.handle_key(&key, toggle);
            return;
        }
        if self.tree.is_some() {
            self.handle_tree_key(key);
            return;
        }
        if self.screen.is_some() {
            self.handle_screen_key(key);
            return;
        }
        if self.viewer.is_some() {
            self.handle_viewer_key(key);
            return;
        }
        if self.search.is_some() {
            self.handle_search_key(key);
            return;
        }
        if self.compare.is_some() {
            self.handle_compare_key(key);
            return;
        }
        if self.dircmp.is_some() {
            self.handle_dircmp_key(key);
            return;
        }
        if self.rename.is_some() {
            self.handle_rename_key(key);
            return;
        }
        if self.menu.is_some() {
            self.handle_menu_key(key);
            return;
        }
        if self.trash_views[self.active].is_some() {
            self.handle_trash_key(key);
            return;
        }
        let Some(action) = self.settings.keymap.lookup(Context::Panel, &key) else {
            return;
        };
        self.panel_action(action);
    }

    /// Stop the app; `cd` = the shell should follow the active panel.
    fn quit(&mut self, cd: bool) {
        let (running, waiting) = (
            self.queue.running().is_some() as usize,
            self.queue.waiting(),
        );
        if running + waiting > 0 {
            // jobs would be lost: ask first, and say what happens to them
            let mut lines = vec![crate::tr!(
                "실행 중 {running}개, 대기 {waiting}개 작업이 있음",
                "{running} job running, {waiting} waiting"
            )];
            lines.push(
                crate::i18n::t(
                    "종료하면 실행 중인 작업은 취소하고 대기 중인 작업은 버립니다.",
                    "Quitting cancels the running job and drops the waiting ones.",
                )
                .into(),
            );
            if self.task_job.is_some() {
                // a delete has no way to stop part-way
                lines.push(
                    crate::i18n::t(
                        "실행 중인 삭제는 중간에 멈출 수 없어 일부만 끝날 수 있습니다.",
                        "A running delete cannot be stopped part-way: only some items may be done.",
                    )
                    .into(),
                );
            }
            self.dialog = Some((
                Dialog::danger(
                    crate::i18n::t("작업이 남아 있음", "Jobs are not finished"),
                    lines,
                ),
                PendingAction::QuitJobs { cd },
            ));
            return;
        }
        self.cd_on_exit = cd;
        self.running = false;
    }

    /// Quit with jobs: the waiting ones are dropped, the running one is told
    /// to stop (its worker cleans up a partial file; `main` waits for it in
    /// [`finish_jobs`](Self::finish_jobs)).
    fn quit_dropping_jobs(&mut self, cd: bool) {
        self.quitting = true;
        self.queue.drop_waiting();
        if let Some(job) = self.job.as_mut() {
            job.handle.cancel();
            job.cancelling = true;
        }
        self.cd_on_exit = cd;
        self.running = false;
    }

    /// Stop everything now (the app is going down on an error).
    pub fn abort_jobs(&mut self) {
        self.quit_dropping_jobs(false);
    }

    /// What may be left behind when the wait after quitting ran out.
    pub fn unfinished_note(&self) -> String {
        let mut parts = Vec::new();
        if self.job.as_ref().is_some_and(|j| !j.handle.is_finished()) {
            parts.push(
                crate::i18n::t(
                    "복사 중이던 임시 파일(.hdir-…)과, 덮어쓰던 원본이 백업 이름(.hdir-…)으로 남았을 수 있음",
                    "a partly copied temp file (.hdir-…) may be left, and an overwritten original may remain under a backup name (.hdir-…)",
                )
                .to_string(),
            );
        }
        if self.task_job.is_some() && self.task.is_some() {
            parts.push(
                crate::i18n::t(
                    "삭제가 일부만 끝났을 수 있음",
                    "a delete may be only partly done",
                )
                .to_string(),
            );
        }
        parts.join(" · ")
    }

    /// After quitting: give a stopped job a moment to remove its partial
    /// file. `false` when it was still going on at the end.
    pub fn finish_jobs(&mut self, timeout: Duration) -> bool {
        let end = std::time::Instant::now() + timeout;
        loop {
            // a running delete cannot be stopped: it is waited for, within
            // the same limit, and its end is taken in
            if self.task_job.is_some() {
                self.tick_task();
            }
            let job_over = self.job.as_ref().is_none_or(|j| j.handle.is_finished());
            let delete_over = self.task_job.is_none() || self.task.is_none();
            if job_over && delete_over {
                return true;
            }
            if std::time::Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // ---- job list ----

    fn open_job_list(&mut self) {
        self.status = None;
        self.set_list_row(0);
        self.show_listed_note();
    }

    /// The row the list's cursor is on: the job it was put on, wherever that
    /// job is in the list now (rows move when a job ends).
    fn list_row(&self) -> usize {
        let Some(pos) = self.job_list else {
            return 0;
        };
        let rows = self.queue.rows();
        let last = rows.len().saturating_sub(1);
        match pos.id.and_then(|id| rows.iter().position(|j| j.id == id)) {
            Some(i) => i,
            // its job was dropped from the list: stay near, but never on a
            // live job (the next Delete would cancel it)
            None => {
                let row = pos.row.min(last);
                match rows.get(row) {
                    Some(j) if !j.state.finished() => {
                        rows.iter().rposition(|j| j.state.finished()).unwrap_or(row)
                    }
                    _ => row,
                }
            }
        }
    }

    fn set_list_row(&mut self, row: usize) {
        let id = self.queue.rows().get(row).map(|j| j.id);
        self.job_list = Some(ListPos { id, row });
    }

    /// The row under the list's cursor says why it ended, in the status line.
    fn show_listed_note(&mut self) {
        if self.job_list.is_none() {
            return;
        }
        let row = self.list_row();
        self.status = self
            .queue
            .rows()
            .get(row)
            .and_then(|j| j.note.clone())
            .map(|n| n.chars().take(200).collect());
    }

    fn close_job_list(&mut self) {
        // what was shown is dismissed; a failure that never was stays
        self.queue.clear_seen();
        self.job_list = None;
        self.status = None;
    }

    fn handle_job_list_key(&mut self, key: KeyEvent) {
        if self.job_list.is_none() {
            return;
        }
        let cur = self.list_row();
        let last = self.queue.rows().len().saturating_sub(1);
        let page = self.page_height.max(1);
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let opener = self.settings.keymap.lookup(Context::Panel, &key) == Some(Action::JobList);
        let menu_move = self.settings.keymap.lookup(Context::Menu, &key);
        let mut says_something = false;
        match key.code {
            _ if opener => return self.close_job_list(),
            KeyCode::Enter => {
                let asking = self
                    .queue
                    .rows()
                    .get(cur)
                    .filter(|j| j.asking && j.state == tasks::State::Running)
                    .map(|j| j.id);
                self.close_job_list();
                if let Some(id) = asking {
                    self.ask_wanted = Some(id);
                    self.open_pending_conflict();
                }
                return;
            }
            KeyCode::Esc => return self.close_job_list(),
            // letters the menus move with (the vim preset's j / k)
            KeyCode::Char(_) if menu_move == Some(Action::CursorUp) => {
                self.set_list_row(cur.saturating_sub(1))
            }
            KeyCode::Char(_) if menu_move == Some(Action::CursorDown) => {
                self.set_list_row((cur + 1).min(last))
            }
            KeyCode::Char('q') if plain => return self.close_job_list(),
            KeyCode::Up => self.set_list_row(cur.saturating_sub(1)),
            KeyCode::Down => self.set_list_row((cur + 1).min(last)),
            KeyCode::PageUp => self.set_list_row(cur.saturating_sub(page)),
            KeyCode::PageDown => self.set_list_row((cur + page).min(last)),
            KeyCode::Home => self.set_list_row(0),
            KeyCode::End => self.set_list_row(last),
            KeyCode::Delete => {
                self.cancel_listed(cur);
                says_something = true;
            }
            KeyCode::Char('x') if plain => {
                self.cancel_listed(cur);
                says_something = true;
            }
            KeyCode::Char('c') if plain => {
                self.queue.clear_finished();
                self.set_list_row(cur.min(self.queue.rows().len().saturating_sub(1)));
            }
            _ => {}
        }
        // a cancel has its own message; moving shows why the row ended
        if !says_something {
            self.show_listed_note();
        }
    }

    /// Cancel the job on list row `row` (waiting or running) and no other.
    fn cancel_listed(&mut self, row: usize) {
        let Some(id) = self.queue.rows().get(row).map(|j| j.id) else {
            return;
        };
        // the user's cursor was on a job that has been dropped from the list
        // meanwhile: nothing is cancelled in its place
        if self.job_list.is_some_and(|p| p.id.is_some_and(|i| i != id)) {
            self.status = Some(crate::i18n::t("이미 끝난 작업", "That job is already over").into());
            return;
        }
        match self.queue.cancel(id) {
            tasks::Cancel::Removed(held) => {
                self.give_back_selection(id, &[]);
                for h in &held {
                    self.give_back_selection(*h, &[]);
                }
                let mut status =
                    crate::i18n::t("대기 작업을 취소함", "Waiting job cancelled").to_string();
                if !held.is_empty() {
                    status.push_str(&held_note(held.len()));
                }
                self.status = Some(status);
            }
            tasks::Cancel::Running => match self.job.as_mut() {
                Some(job) if job.id == id => {
                    job.handle.cancel();
                    job.cancelling = true;
                    // its question (if any) is moot
                    self.pending_conflict = None;
                    self.pending_large = None;
                    self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
                }
                _ => {
                    self.status = Some(
                        crate::i18n::t(
                            "삭제는 시작된 뒤에는 취소할 수 없음",
                            "A delete cannot be cancelled once it has started",
                        )
                        .into(),
                    );
                }
            },
            tasks::Cancel::NotLive => {
                self.status =
                    Some(crate::i18n::t("이미 끝난 작업", "That job is already over").into());
            }
        }
    }

    /// Directory the shell should `cd` to on exit, or `None` (quit without cd).
    pub fn exit_cwd(&self) -> Option<&Path> {
        if !self.cd_on_exit {
            return None;
        }
        if self.active_panel().location.is_remote() {
            // The shell cannot cd to a remote path: use the last local dir.
            return self.local_cwds[self.active].as_deref();
        }
        if let Location::Archive(a) = &self.active_panel().location {
            // the shell cannot cd into an archive: the folder that holds it
            return a.path.parent();
        }
        Some(self.active_panel().cwd.as_path())
    }

    fn handle_cmdline_key(&mut self, key: KeyEvent) {
        let Some(line) = self.cmdline.as_mut() else {
            return;
        };
        match line.key(key, &self.cmd_history) {
            CmdEvent::Pending => {}
            CmdEvent::Cancel => self.cmdline = None,
            CmdEvent::Run(cmd) => {
                self.cmdline = None;
                self.run_command_line(cmd.trim());
            }
        }
    }

    /// Quick filter (Ctrl+F): open the input on the active panel's filter.
    fn open_filter(&mut self) {
        self.status = None;
        let value = self.active_panel().filter().unwrap_or("").to_string();
        self.filter_input = Some(FilterInput {
            panel: self.active,
            cursor: value.chars().count(),
            value,
        });
    }

    /// Each edit narrows the panel at once; Enter keeps the filter, Esc
    /// removes it. Up/Down and paging still move the cursor in the list.
    fn handle_filter_key(&mut self, key: KeyEvent) {
        let page = self.page_height.max(1);
        let Some(input) = self.filter_input.as_mut() else {
            return;
        };
        let idx = input.panel.min(1);
        match key.code {
            KeyCode::Esc => {
                self.filter_input = None;
                self.panels[idx].clear_filter();
            }
            KeyCode::Enter => {
                self.filter_input = None;
                self.panels[idx].commit_filter();
                // typing showed nothing; say now why the list is not narrowed
                self.status = self.panels[idx].filter_error();
            }
            KeyCode::Up => self.panels[idx].move_up(),
            KeyCode::Down => self.panels[idx].move_down(),
            KeyCode::PageUp => self.panels[idx].page_up(page),
            KeyCode::PageDown => self.panels[idx].page_down(page),
            _ => {
                let before = input.value.clone();
                crate::dialog::input_key(&mut input.value, &mut input.cursor, key);
                if input.value != before {
                    let text = input.value.clone();
                    let now = (self.clock)();
                    self.panels[idx].preview_filter_at(&text, now);
                }
            }
        }
    }

    /// Keep the typing state honest: the filter input ends (what it hides
    /// leaves the selection) when another window shows or another panel
    /// became active, and no panel stays in typing mode without an input.
    fn sync_filter(&mut self) {
        let other_window = self.dialog.is_some()
            || self.screen.is_some()
            || self.viewer.is_some()
            || self.menu.is_some()
            || self.tree.is_some()
            || self.search.is_some()
            || self.compare.is_some()
            || self.dircmp.is_some()
            || self.rename.is_some()
            || self.cmdline.is_some();
        // its panel went to another folder: the filter was dropped with the
        // old listing, and the typed text is not about the new one
        let dropped = |f: &FilterInput, panels: &[Panel; 2]| {
            !f.value.trim().is_empty() && panels[f.panel].filter().is_none()
        };
        if let Some(f) = &self.filter_input
            && (other_window || f.panel != self.active || dropped(f, &self.panels))
        {
            self.filter_input = None;
        }
        let open = self.filter_input.as_ref().map(|f| f.panel);
        for (i, panel) in self.panels.iter_mut().enumerate() {
            if panel.editing && open != Some(i) {
                panel.commit_filter();
            }
        }
    }

    /// `+` / `-`: ask for a pattern.
    fn open_select_pattern(&mut self, select: bool) {
        self.status = None;
        self.show_select_pattern(select, "*");
    }

    /// The `+` / `-` input holding `initial`.
    fn show_select_pattern(&mut self, select: bool, initial: &str) {
        let (title, prompt) = if select {
            (
                crate::i18n::t("선택", "Select"),
                crate::i18n::t(
                    "패턴 (; 여러 개, 끝 /=폴더, 예 *.log >10M older:7d):",
                    "Pattern (; several, end / = folders, e.g. *.log >10M older:7d):",
                ),
            )
        } else {
            (
                crate::i18n::t("선택 해제", "Unselect"),
                crate::i18n::t(
                    "패턴 (; 여러 개, 끝 /=폴더, 예 *.log >10M older:7d):",
                    "Pattern (; several, end / = folders, e.g. *.log >10M older:7d):",
                ),
            )
        };
        self.dialog = Some((
            Dialog::input(title, prompt, initial),
            PendingAction::SelectPattern { select },
        ));
    }

    /// Alt+= / Alt+-: the files with the cursor file's extension.
    fn select_same_extension(&mut self, select: bool) {
        self.status = None;
        match self.active_panel_mut().select_same_extension(select) {
            Some(_) => self.selection_status(),
            None => {
                self.status = Some(
                    crate::i18n::t(
                        "파일에 커서를 두고 누르세요 (폴더는 해당 없음)",
                        "Put the cursor on a file (folders do not count)",
                    )
                    .to_string(),
                )
            }
        }
    }

    fn selection_status(&mut self) {
        let n = self.active_panel().selected.len();
        self.status = Some(crate::tr!("{n}개 선택", "{n} selected"));
    }

    fn run_command_line(&mut self, cmd: &str) {
        if cmd.is_empty() {
            return;
        }
        self.cmd_history.push(cmd);
        self.status = None;
        if let Some(lc) = cmdline::parse_location_cmd(cmd) {
            match lc {
                LocationCmd::Local => self.switch_local(self.active),
                LocationCmd::Ssh { host, path } => self.connect_by_name(self.active, &host, path),
                LocationCmd::SshUsage => {
                    self.status = Some(
                        crate::i18n::t("사용법: ssh 호스트[:경로]", "Usage: ssh host[:path]")
                            .into(),
                    )
                }
            }
            return;
        }
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            self.run_remote_command_line(session, cwd, cmd);
            return;
        }
        if let Some(target) = cmdline::parse_cd(cmd, self.home_dir.as_deref()) {
            self.change_dir_to(&cwd, &target);
            return;
        }
        self.pending_shell = Some(ShellJob {
            cmd: cmd.to_string(),
            cwd,
            session: None,
        });
    }

    /// A command line on a remote panel: `cd` is resolved on the server
    /// (never leaves the TUI), everything else runs on `ssh -t`.
    fn run_remote_command_line(&mut self, session: Arc<RemoteSession>, cwd: PathBuf, cmd: &str) {
        if !session.is_alive() {
            self.status = Some(disconnected_msg().into());
            return;
        }
        // "~" stands for the remote home; `~/x` becomes `~/x` again.
        match cmdline::parse_cd(cmd, Some(Path::new("~"))) {
            None => {
                self.pending_shell = Some(ShellJob {
                    cmd: cmd.to_string(),
                    cwd,
                    session: Some(session),
                });
            }
            Some(target) => {
                let text = match target {
                    CdTarget::Home => "~".to_string(),
                    CdTarget::Prev => match &self.prev_dirs[self.active] {
                        Some(p) => p.to_string_lossy().into_owned(),
                        None => {
                            self.status = Some(
                                crate::i18n::t("이전 디렉터리 없음", "No previous directory")
                                    .into(),
                            );
                            return;
                        }
                    },
                    CdTarget::Path(p) => p.to_string_lossy().into_owned(),
                };
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let sess = Arc::clone(&session);
                self.task = Some(BgTask::spawn(
                    BgKind::RemoteCd {
                        panel: self.active,
                        session,
                    },
                    move || BgResult::RemoteCd(remote_ops::resolve_cd(&sess, &cwd, &text)),
                ));
                self.status = Some(crate::i18n::t("이동 중…", "Moving…").into());
            }
        }
    }

    fn change_dir_to(&mut self, cwd: &Path, target: &CdTarget) {
        let prev = self.prev_dirs[self.active].as_deref();
        match cmdline::resolve_cd(cwd, target, self.home_dir.as_deref(), prev) {
            Ok(dir) => {
                self.invalidate_probe();
                let id = self.next_id();
                let req = self
                    .active_panel_mut()
                    .begin_change_dir(id, dir, None, LoadKind::Enter);
                self.dispatch(self.active, req);
            }
            Err(e) => self.status = Some(e),
        }
    }

    // ---- ssh panels (HDIR-35/43/44) ----

    /// `[[servers]]` merged with `~/.ssh/config` aliases (picker order).
    fn servers(&self) -> Vec<Server> {
        servers::merge(&self.ssh_hosts, &self.settings.config.servers).0
    }

    /// Alt+F1/F2: choose local or a server for panel `idx`.
    fn open_location_menu(&mut self, idx: usize) {
        let servers = self.servers();
        let drives = self.drives.clone();
        let mut items = vec![crate::i18n::t("로컬", "Local").to_string()];
        items.extend(
            drives
                .iter()
                .map(|d| crate::tr!("{}  드라이브", "{}  drive", d.display())),
        );
        items.extend(servers.iter().map(|s| {
            // ssh aliases show where they point (user@hostname) when known.
            let detail = self
                .ssh_hosts
                .iter()
                .find(|h| s.from_ssh_config && h.alias == s.host)
                .and_then(|h| {
                    let host = h.hostname.as_deref()?;
                    Some(match &h.user {
                        Some(u) => format!("{u}@{host}"),
                        None => host.to_string(),
                    })
                })
                .unwrap_or_else(|| s.host.clone());
            if detail == s.name {
                s.name.clone()
            } else {
                format!("{}  ({detail})", s.name)
            }
        }));
        let title = if idx == 0 {
            crate::i18n::t("왼쪽 패널", "Left panel")
        } else {
            crate::i18n::t("오른쪽 패널", "Right panel")
        };
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(title, items, 0),
            kind: MenuKind::Location {
                panel: idx,
                drives,
                servers,
            },
        });
    }

    /// `:ssh host[:path]`: a known server name, else an ssh destination as is.
    fn connect_by_name(&mut self, idx: usize, host: &str, path: Option<String>) {
        let server = self
            .servers()
            .into_iter()
            .find(|s| s.name == host)
            .unwrap_or_else(|| Server {
                name: host.to_string(),
                host: host.to_string(),
                port: None,
                start_path: None,
                theme: None,
                from_ssh_config: false,
            });
        self.connect_server(idx, server, path);
    }

    fn connect_server(&mut self, idx: usize, server: Server, path: Option<String>) {
        let path = path.or_else(|| server.start_path.clone());
        let target = SshTarget {
            host: server.host.clone(),
            port: server.port,
            control_path: self.control_path.clone(),
        };
        self.start_connect(idx, ConnectKind::New { server, path }, target);
    }

    fn start_connect(&mut self, idx: usize, kind: ConnectKind, target: SshTarget) {
        self.connect_gen += 1;
        let job = ConnectJob {
            idx,
            attempt: self.connect_gen,
            kind,
            target,
        };
        self.connecting[idx] = Some(job.attempt);
        self.pending_master.retain(|j| j.idx != idx);
        self.status = Some(crate::tr!("연결 중… {}", "Connecting… {}", job.target.host));
        self.spawn_connect(job, false);
    }

    /// Run the non-interactive part of a connect on a worker. `authed`: the
    /// master was just started on the terminal, skip the liveness check.
    fn spawn_connect(&self, job: ConnectJob, authed: bool) {
        let cmd = Arc::clone(&self.cmd);
        let tx = self.connect_tx.clone();
        std::thread::spawn(move || {
            let (idx, attempt) = (job.idx, job.attempt);
            if !authed {
                if let Err(e) = session::ensure_control_dir(&job.target.control_path) {
                    let result = Err(crate::tr!("소켓 디렉터리: {e}", "Socket directory: {e}"));
                    let _ = tx.send(ConnectMsg::Done {
                        idx,
                        attempt,
                        result,
                    });
                    return;
                }
                if !session::master_alive(&*cmd, &job.target) {
                    let _ = tx.send(ConnectMsg::NeedAuth(job));
                    return;
                }
            }
            let result = match &job.kind {
                ConnectKind::New { server, path } => {
                    session::establish(&cmd, &server.name, job.target.clone(), path.as_deref())
                        .map(ConnectDone::Established)
                }
                ConnectKind::Reconnect(s) => {
                    if s.revive() {
                        Ok(ConnectDone::Revived)
                    } else {
                        Err(crate::i18n::t("연결 끊김", "Connection lost").to_string())
                    }
                }
            };
            // Without a master every command logs in again on its own, which
            // only works with keys: say so when that is what failed.
            let result = result.map_err(|e| {
                if remote::uses_master(&job.target) {
                    e
                } else {
                    crate::tr!(
                        "{e} · 이 OS의 ssh는 연결 유지를 지원하지 않아 키 인증(ssh-agent)이 필요함", "{e} · ssh on this OS cannot keep connections open, so key auth (ssh-agent) is required"
                    )
                }
            });
            let _ = tx.send(ConnectMsg::Done {
                idx,
                attempt,
                result,
            });
        });
    }

    /// Is a connect in flight (including one waiting for the terminal)?
    pub fn is_connecting(&self) -> bool {
        self.connecting.iter().any(Option::is_some)
    }

    pub fn has_pending_master(&self) -> bool {
        !self.pending_master.is_empty()
    }

    /// Run the queued `ssh -fN` on the real terminal (password / host key
    /// prompts): `suspend` leaves the TUI, runs the closure, and re-enters.
    pub fn run_master(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let job = loop {
            let Some(job) = self.pending_master.pop_front() else {
                return;
            };
            if self.connecting[job.idx] == Some(job.attempt) {
                break job;
            } // else superseded
        };
        let cmd = Arc::clone(&self.cmd);
        let mut result: EditResult = Err(crate::i18n::t("실행되지 않음", "Not run").into());
        let outcome = suspend(&mut || {
            result = session::start_master(&*cmd, &job.target);
            result.clone()
        });
        match (outcome, result) {
            (Err(e), _) => {
                self.connecting[job.idx] = None;
                self.status = Some(crate::tr!(
                    "터미널 복귀 실패: {e}",
                    "Terminal restore failed: {e}"
                ));
            }
            (Ok(_), Ok(())) => {
                self.status = Some(crate::tr!("연결 중… {}", "Connecting… {}", job.target.host));
                self.spawn_connect(job, true);
            }
            (Ok(_), Err(e)) => {
                self.connecting[job.idx] = None;
                self.status = Some(crate::tr!("연결 실패: {e}", "Connection failed: {e}"));
            }
        }
    }

    /// Apply finished connect attempts; returns true when anything changed.
    fn tick_connect(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.connect_rx.try_recv() {
            match msg {
                ConnectMsg::NeedAuth(job) => {
                    if self.connecting[job.idx] == Some(job.attempt) {
                        self.status = Some(crate::tr!(
                            "인증 필요: {}",
                            "Authentication required: {}",
                            job.target.host
                        ));
                        self.pending_master.retain(|j| j.idx != job.idx);
                        // Workers answer in any order; ask in request order.
                        let at = self
                            .pending_master
                            .iter()
                            .position(|j| j.attempt > job.attempt)
                            .unwrap_or(self.pending_master.len());
                        self.pending_master.insert(at, job);
                        changed = true;
                    }
                }
                ConnectMsg::Done {
                    idx,
                    attempt,
                    result,
                } => {
                    if self.connecting[idx] != Some(attempt) {
                        continue;
                    }
                    self.connecting[idx] = None;
                    changed = true;
                    match result {
                        Ok(ConnectDone::Established(e)) => self.attach_remote(idx, e),
                        Ok(ConnectDone::Revived) => {
                            self.status = Some(crate::i18n::t("재연결됨", "Reconnected").into());
                            self.reload_remote_panels();
                        }
                        Err(e) => {
                            self.status =
                                Some(crate::tr!("연결 실패: {e}", "Connection failed: {e}"))
                        }
                    }
                }
            }
        }
        changed
    }

    fn attach_remote(&mut self, idx: usize, est: Established) {
        if !self.panels[idx].location.is_remote() {
            self.local_cwds[idx] = Some(self.panels[idx].real_cwd());
        }
        self.trash_views[idx] = None;
        self.prev_dirs[idx] = None;
        self.invalidate_probe();
        self.status = Some(crate::tr!("{} 연결됨", "{} connected", est.session.name));
        self.panels[idx].set_location(Location::Remote(est.session), est.start);
        self.active = idx;
        self.reload_panel(idx, None);
    }

    /// Reload every panel showing a remote location (after a reconnect).
    fn reload_remote_panels(&mut self) {
        for i in 0..2 {
            if self.panels[i].location.is_remote() {
                self.reload_panel(i, None);
            }
        }
    }

    /// `:local` / picking "로컬": back to the last local directory.
    /// Show the local folder `dir` in panel `idx` (leaving a server if it
    /// showed one): a drive picked in the location menu.
    fn go_local_dir(&mut self, idx: usize, dir: PathBuf) {
        self.go_local_dir_focus(idx, dir, None);
    }

    /// [`go_local_dir`](Self::go_local_dir) with the cursor on `focus`.
    fn go_local_dir_focus(&mut self, idx: usize, dir: PathBuf, focus: Option<OsString>) {
        self.connecting[idx] = None;
        self.pending_master.retain(|j| j.idx != idx);
        self.invalidate_probe();
        self.status = None;
        if self.panels[idx].location.is_remote() {
            self.prev_dirs[idx] = None;
            self.panels[idx].set_location(Location::Local, dir);
            self.reload_panel(idx, focus);
            return;
        }
        let id = self.next_id();
        let req = self.panels[idx].begin_change_dir(id, dir, focus, LoadKind::Enter);
        self.dispatch(idx, req);
    }

    fn switch_local(&mut self, idx: usize) {
        self.connecting[idx] = None;
        self.pending_master.retain(|j| j.idx != idx);
        if self.panels[idx].location.is_archive() {
            // "Local" leaves an archive too: to the folder that holds it
            let p = &self.panels[idx];
            let dir = p.real_cwd();
            let name = p
                .location
                .archive()
                .and_then(|a| a.path.file_name())
                .map(OsString::from);
            self.go_local_dir_focus(idx, dir, name);
            return;
        }
        if !self.panels[idx].location.is_remote() {
            self.status = Some(crate::i18n::t("이미 로컬 패널", "Already a local panel").into());
            return;
        }
        let cwd = self.local_cwds[idx]
            .take()
            .or_else(|| self.home_dir.clone())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        self.invalidate_probe();
        self.prev_dirs[idx] = None;
        self.panels[idx].set_location(Location::Local, cwd);
        self.status = None;
        self.reload_panel(idx, None);
    }

    /// Theme used to draw panel `idx`: remote panels follow their server's
    /// theme rule, everything else the current mode's theme.
    pub fn panel_theme(&self, idx: usize) -> Theme {
        let Some(sess) = self.panels[idx].location.session() else {
            return self.theme.clone();
        };
        let server = Server {
            name: sess.name.clone(),
            host: sess.target.host.clone(),
            port: sess.target.port,
            start_path: None,
            theme: None,
            from_ssh_config: false,
        };
        let global = self.settings.config.theme.name_for(self.mode);
        let name = servers::theme_for(&server, &self.settings.config.servers, global);
        if name == global {
            return self.theme.clone();
        }
        let (t, _) = theme::resolve(&name, &self.settings.user_themes);
        if self.truecolor { t } else { t.to_256() }
    }

    pub fn has_pending_shell(&self) -> bool {
        self.pending_shell.is_some()
    }

    /// Run the queued command line command: `suspend` leaves the TUI, calls
    /// the closure (shell, then the exit code and a key prompt) and re-enters;
    /// then both panels reload and the exit code goes to the status line.
    pub fn run_shell(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let Some(job) = self.pending_shell.take() else {
            return;
        };
        let launcher = Arc::clone(&self.launcher);
        // A remote command runs through the local `ssh`; the local process
        // has no meaningful cwd of its own.
        let (argv, run_cwd) = match &job.session {
            Some(s) => (
                remote::remote_shell_argv(
                    &s.target,
                    &crate::platform::remote_bytes(job.cwd.as_os_str()),
                    &job.cmd,
                ),
                PathBuf::from("."),
            ),
            None => (
                cmdline::shell_argv(&self.shell_path, &job.cmd),
                job.cwd.clone(),
            ),
        };
        let mut result: Result<i32, String> =
            Err(crate::i18n::t("실행되지 않음", "Not run").into());
        let outcome = suspend(&mut || {
            let r = launcher.run_shell(&argv, &run_cwd);
            if let Ok(code) = &r {
                launcher.wait_key_after(*code);
            }
            let out = r.as_ref().map(|_| ()).map_err(Clone::clone);
            result = r;
            out
        });
        self.reload_both();
        self.status = Some(match (outcome, result) {
            (Err(e), _) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
            (Ok(_), Ok(code)) => {
                crate::tr!("종료 코드 {code}: {}", "Exit code {code}: {}", job.cmd)
            }
            (Ok(_), Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", job.cmd),
        });
    }

    /// Run a panel-context action.
    fn panel_action(&mut self, action: Action) {
        let page = self.page_height.max(1);
        if let Some(block) = archive_block(
            action,
            self.active_panel().location.is_archive(),
            self.other_panel().location.is_archive(),
        ) {
            self.status = Some(match block {
                ArchiveBlock::ReadOnly => archive_read_only(),
                ArchiveBlock::Unsupported => archive_unsupported(),
            });
            return;
        }
        let remote_here = self.active_panel().location.is_remote();
        if action == Action::TrashView && remote_here {
            self.status = Some(crate::i18n::t("원격: 휴지통 없음", "Remote: no trash").into());
            return;
        }
        match action {
            Action::CancelJob => {
                if let Some(job) = self.job.as_mut() {
                    job.handle.cancel();
                    job.cancelling = true;
                    self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
                }
            }
            Action::JobList => self.open_job_list(),
            Action::Properties => {
                if self.props.open_entry(&self.panels[self.active]) {
                    self.invalidate_probe();
                    self.status = None;
                }
            }
            Action::Copy => self.open_transfer(JobKind::Copy),
            Action::Move => self.open_transfer(JobKind::Move),
            Action::Undo => self.undo(),
            Action::Mkdir => self.open_mkdir(),
            Action::Rename => self.open_rename(),
            Action::TrashView => self.open_trash_view(),
            Action::Delete => self.open_trash(),
            Action::Quit | Action::QuitNoCd => self.quit(action == Action::Quit),
            Action::SwitchPanel => {
                self.invalidate_probe();
                self.active = 1 - self.active;
            }
            Action::FocusLeft => self.focus_panel(0),
            Action::FocusRight => self.focus_panel(1),
            Action::CursorUp => self.navigate(Panel::move_up),
            Action::CursorDown => self.navigate(Panel::move_down),
            Action::PageUp => self.navigate(|p| p.page_up(page)),
            Action::PageDown => self.navigate(|p| p.page_down(page)),
            Action::Home => self.navigate(Panel::home),
            Action::End => self.navigate(Panel::end),
            Action::Parent => {
                self.status = None;
                self.invalidate_probe();
                let id = self.next_id();
                if let Some(req) = self.active_panel_mut().begin_parent(id) {
                    self.dispatch(self.active, req);
                }
            }
            Action::ToggleHidden => {
                self.status = None;
                let id = self.next_id();
                let req = self.active_panel_mut().begin_toggle_hidden(id);
                self.dispatch(self.active, req);
            }
            Action::Enter => {
                self.status = None;
                if let Some(sess) = self.active_panel().location.session()
                    && !sess.is_alive()
                {
                    let sess = Arc::clone(sess);
                    let target = sess.target.clone();
                    self.start_connect(self.active, ConnectKind::Reconnect(sess), target);
                    return;
                }
                let id = self.next_id();
                match self.active_panel_mut().begin_enter(id) {
                    AsyncEnter::Opened(path) => self.activate_file(path),
                    AsyncEnter::Load(req) => {
                        self.invalidate_probe();
                        self.dispatch(self.active, req);
                    }
                    AsyncEnter::Nothing => self.show_panel_error(),
                }
            }
            Action::ToggleSelect => {
                self.status = None;
                let panel = self.active_panel_mut();
                if let Some(e) = panel.current()
                    && e.kind != EntryKind::Parent
                {
                    let name = e.os_name.clone();
                    if !panel.selected.remove(&name) {
                        panel.selected.insert(name);
                    }
                }
                self.active_panel_mut().move_down();
            }
            Action::ToggleMode => {
                self.set_mode(self.mode.toggled());
                self.status = Some(crate::tr!("모드: {:?}", "Mode: {:?}", self.mode));
            }
            Action::View => self.open_viewer(),
            Action::Edit => self.open_editor(),
            Action::CommandLine => {
                self.status = None;
                self.cmdline = Some(CmdLine::default());
            }
            Action::ConnectLeft => self.open_location_menu(0),
            Action::ConnectRight => self.open_location_menu(1),
            Action::OpenWith => self.open_with_menu(),
            Action::Menu => self.open_main_menu(),
            Action::Help => self.open_help(),
            Action::Favorites => self.open_favorites(0),
            Action::Hotlist1
            | Action::Hotlist2
            | Action::Hotlist3
            | Action::Hotlist4
            | Action::Hotlist5
            | Action::Hotlist6
            | Action::Hotlist7
            | Action::Hotlist8
            | Action::Hotlist9 => self.jump_favorite(action.hotlist_number().unwrap_or(0)),
            Action::History => self.open_history(),
            Action::Tree => self.open_tree(),
            Action::FindFiles => self.open_find_files(),
            Action::Sort => self.open_sort(),
            Action::Filter => self.open_filter(),
            Action::MultiRename => self.open_multi_rename(),
            Action::CompareFiles => self.open_compare(),
            Action::CompareDirs => self.open_dircmp(),
            Action::QuickView => self.toggle_quick_view(),
            Action::CycleColumns => self.cycle_columns(),
            Action::CopyPath => self.copy_path(),
            Action::SelectPattern => self.open_select_pattern(true),
            Action::UnselectPattern => self.open_select_pattern(false),
            Action::SelectSameExt => self.select_same_extension(true),
            Action::UnselectSameExt => self.select_same_extension(false),
            Action::InvertSelect => {
                self.active_panel_mut().invert_selection();
                self.selection_status();
            }
            Action::Confirm
            | Action::Cancel
            | Action::ScrollLeft
            | Action::ScrollRight
            | Action::Expand
            | Action::Collapse
            | Action::ExpandAll
            | Action::CollapseAll
            | Action::ToggleMarkdown
            | Action::DirToRight
            | Action::DirToLeft
            | Action::DirSkip
            | Action::DirClear
            | Action::DirApply
            | Action::DirShowOnlyLeft
            | Action::DirShowOnlyRight
            | Action::DirShowSame
            | Action::DirShowNewer
            | Action::DirShowDiffer
            | Action::DirSubdirs
            | Action::DirContent
            | Action::NextHunk
            | Action::PrevHunk
            | Action::ToggleEqual
            | Action::ItemUp
            | Action::ItemDown
            | Action::Separator
            | Action::AddLabeled
            | Action::AddPair
            | Action::AddPairLabeled
            | Action::Search
            | Action::SearchNext => {}
        }
    }

    /// F4: queue an edit of the current file; the main loop runs it through
    /// [`App::run_edit`] (it needs the terminal handle).
    fn open_editor(&mut self) {
        let panel = self.active_panel();
        let Some(e) = panel.current() else {
            return;
        };
        let is_dir = match e.kind {
            EntryKind::Parent | EntryKind::Dir => true,
            EntryKind::Symlink { target_is_dir } => target_is_dir,
            EntryKind::File => false,
        };
        if is_dir {
            return;
        }
        let path = panel.cwd.join(&e.os_name);
        match panel.location.session().cloned() {
            Some(session) => self.start_remote_fetch(session, path, FetchPurpose::Edit),
            None => self.queue_edit(&path),
        }
    }

    /// Download `remote` on a worker; what happens next depends on `purpose`
    /// (see [`App::tick_task`]).
    fn start_remote_fetch(
        &mut self,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        purpose: FetchPurpose,
    ) {
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let (r, sess) = (remote.clone(), Arc::clone(&session));
        let for_edit = matches!(purpose, FetchPurpose::Edit);
        self.task = Some(BgTask::spawn(
            BgKind::RemoteFetch {
                panel: self.active,
                session,
                remote,
                purpose,
            },
            move || BgResult::RemoteFetch(remote_ops::fetch(&sess, &r, for_edit)),
        ));
        self.status = Some(crate::i18n::t("내려받는 중…", "Downloading…").into());
    }

    /// The download for an F4 edit is done: queue the editor on the copy.
    fn begin_remote_edit(
        &mut self,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        copy: EditCopy,
        panel: usize,
    ) {
        let Some(name) = remote.file_name().map(OsString::from) else {
            return;
        };
        let (visual, editor) = &self.editor_vars;
        match editor::editor_argv(visual.as_deref(), editor.as_deref(), &copy.local) {
            Ok(argv) => {
                self.status = None;
                self.pending_edit = Some(EditJob { argv, panel, name });
                self.pending_remote_edit = Some(RemoteEditCtx {
                    session,
                    remote,
                    copy,
                });
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// Queue an edit of `path` (a file in the active panel's directory).
    fn queue_edit(&mut self, path: &std::path::Path) {
        let Some(name) = path.file_name().map(OsString::from) else {
            return;
        };
        let (visual, editor) = &self.editor_vars;
        match editor::editor_argv(visual.as_deref(), editor.as_deref(), path) {
            Ok(argv) => {
                self.status = None;
                self.pending_edit = Some(EditJob {
                    argv,
                    panel: self.active,
                    name,
                });
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// The finished preview for the entry under the cursor, if any.
    pub fn preview_shown(&self) -> Option<&Preview> {
        self.preview.shown_for_wanted()
    }

    /// The flag the running preview worker watches (tests).
    #[cfg(test)]
    fn preview_cancel_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.preview.cancel)
    }

    /// Quick View is on and the window is wide enough to show it.
    fn quick_live(&self) -> bool {
        self.quick_view && self.mode == Mode::Classic && self.term_width >= ui::QUICK_VIEW_MIN_WIDTH
    }

    /// A preview is on screen (Dev's area or Quick View's half), so it is
    /// worth computing. Otherwise nothing is read.
    fn preview_enabled(&self) -> bool {
        self.mode == Mode::Dev || self.quick_live()
    }

    /// A preview is wanted and has not arrived yet.
    pub fn preview_pending(&self) -> bool {
        self.preview_enabled() && self.preview.wanted.is_some() && self.preview_shown().is_none()
    }

    /// Path the preview should show: the active panel's cursor entry.
    fn preview_target(&self) -> Option<PreviewTarget> {
        if !self.preview_enabled() || self.trash_views[self.active].is_some() {
            return None;
        }
        if self.viewer.is_some() {
            // Keep the answer while the viewer covers the screen: closing it
            // on the same file needs no second read.
            return self.preview.wanted.clone();
        }
        let panel = self.active_panel();
        if panel.location.is_archive() && self.mode == Mode::Dev {
            return None;
        }
        if panel.loading.is_some() {
            // Navigating: keep what we had instead of flickering.
            return self.preview.wanted.clone();
        }
        let e = panel.current().filter(|e| e.kind != EntryKind::Parent)?;
        let archive = match panel.location.archive() {
            Some(sess) => Some(ArchiveItem {
                sess: Arc::clone(sess),
                inner: crate::archive::inner_of(&panel.cwd, &sess.path)?,
                name: e.name.clone(),
                file: e.kind == EntryKind::File,
            }),
            None => None,
        };
        Some(PreviewTarget {
            path: panel.cwd.join(&e.os_name),
            session: panel.location.session().cloned(),
            archive,
        })
    }

    /// Drop in-flight results and recompute for the current target (the old
    /// result stays on screen until the new one lands).
    fn preview_refresh(&mut self) {
        self.preview.latest_id += 1;
        self.preview.cancel_in_flight();
        self.preview.requested = false;
        self.preview.wanted_at = Instant::now();
    }

    /// Track the cursor, dispatch a debounced worker for the latest position
    /// and apply fresh results; returns true when a result changed the screen.
    fn tick_preview(&mut self) -> bool {
        let target = self.preview_target();
        let st = &mut self.preview;
        if target != st.wanted {
            st.wanted = target;
            st.wanted_at = Instant::now();
            st.requested = false;
            st.latest_id += 1; // anything in flight is now stale
            st.cancel_in_flight();
            if st.wanted.is_none() {
                st.shown = None;
            }
        }
        let mut changed = false;
        while let Ok((id, path, result)) = st.rx.try_recv() {
            st.in_flight = false;
            if id == st.latest_id {
                st.shown = Some((path, result));
                changed = true;
            }
        }
        if let Some(target) = st.wanted.clone()
            && self.viewer.is_none()
            && !st.requested
            && !st.in_flight
            && st.wanted_at.elapsed() >= self.preview_debounce
        {
            st.requested = true;
            st.in_flight = true;
            let (id, tx) = (st.latest_id, st.tx.clone());
            let runner = Arc::clone(&self.preview_runner);
            let cancel = Arc::clone(&st.cancel);
            std::thread::spawn(move || {
                // A panicking runner must still report back or the single
                // slot would stay occupied forever.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    match (&target.archive, &target.session) {
                        (Some(a), _) if !a.file => Preview::Info(
                            crate::i18n::t("압축 파일 안의 폴더", "Folder in an archive").into(),
                        ),
                        (Some(a), _) => {
                            // 4 bytes past the shown part: a split 4-byte char still leaves the cut visible
                            let max = preview::Limits::PREVIEW.max_bytes as u64 + 4;
                            archive_entry_preview(&a.sess, &a.inner, &a.name, &runner, max, &cancel)
                        }
                        (None, Some(sess)) => {
                            remote_ops::preview(sess, &target.path, preview::Limits::PREVIEW)
                        }
                        (None, None) => runner(&target.path),
                    }
                }))
                .unwrap_or_else(|_| {
                    Preview::Error(crate::i18n::t("미리보기 실패", "Preview failed").into())
                });
                let _ = tx.send((id, target, result));
            });
        }
        changed
    }

    pub fn has_pending_edit(&self) -> bool {
        self.pending_edit.is_some()
    }

    /// The OSC 52 sequence queued by [`App::copy_path`], for the main loop to
    /// write between frames (a frontend without a terminal just never calls it).
    pub fn take_osc52(&mut self) -> Option<Vec<u8>> {
        self.osc_out.take()
    }

    /// Ctrl+Insert / Alt+C: copy the full paths of the selection (else the
    /// cursor entry) to the clipboard. A remote panel copies the remote path.
    fn copy_path(&mut self) {
        use crate::clipboard::{self as clip, BadPath, Method};
        let names = self.selected_or_current();
        if names.is_empty() {
            return;
        }
        let panel = self.active_panel();
        let remote = panel.location.is_remote();
        let paths: Vec<PathBuf> = names
            .iter()
            .map(|n| clip::full_path(&panel.cwd, n, remote))
            .collect();
        let text = match clip::join_paths(&paths) {
            Ok(t) => t,
            Err(e) => {
                let why = match e {
                    BadPath::NotUtf8 => crate::i18n::t("UTF-8이 아닌 이름", "a name is not UTF-8"),
                    BadPath::Control => {
                        crate::i18n::t("제어 문자가 든 이름", "a name has control characters")
                    }
                };
                self.status = Some(crate::tr!(
                    "복사할 수 없음 ({why}): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                    "Not copied ({why}): pasting could split lines or run commands"
                ));
                return;
            }
        };
        let n = paths.len();
        match clip::decide(self.settings.clipboard, &self.clip_env) {
            Method::Unavailable => {
                self.status = Some(
                    crate::i18n::t(
                        "사용할 수 있는 클립보드 명령이 없음 (clipboard = \"osc52\" 참고)",
                        "No clipboard command available (see clipboard = \"osc52\")",
                    )
                    .into(),
                );
            }
            Method::Osc52(wrap) => match clip::emit(text.as_bytes(), wrap) {
                Ok(bytes) => {
                    self.osc_out = Some(bytes);
                    self.status = Some(crate::tr!(
                        "{n}개 경로를 터미널로 보냄 (OSC 52)",
                        "Sent {n} path(s) to the terminal (OSC 52)"
                    ));
                }
                Err(clip::TooLarge) => {
                    self.status = Some(
                        crate::i18n::t(
                            "너무 많아 복사하지 않음 (OSC 52 한도 초과)",
                            "Too much to copy (over the OSC 52 limit)",
                        )
                        .into(),
                    );
                }
            },
            Method::Os(cmd) => {
                if self.clip_busy.swap(true, Ordering::SeqCst) {
                    self.status = Some(
                        crate::i18n::t(
                            "이전 클립보드 복사가 아직 진행 중",
                            "The previous clipboard copy is still running",
                        )
                        .into(),
                    );
                    return;
                }
                /// Frees the slot however the worker ends.
                struct Busy(Arc<AtomicBool>);
                impl Drop for Busy {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::SeqCst);
                    }
                }
                let busy = Busy(Arc::clone(&self.clip_busy));
                let data = clip::encode_stdin(cmd.encoding, &text);
                let runner = Arc::clone(&self.clip_runner);
                let tx = self.spawn_tx.clone();
                let started = std::thread::Builder::new()
                    .name("hdir-clipboard".into())
                    .spawn(move || {
                        let _busy = busy;
                        if let Err(e) = runner.run(&cmd, data) {
                            let _ = tx.send(crate::tr!(
                                "클립보드 복사 실패: {e}",
                                "Clipboard copy failed: {e}"
                            ));
                        }
                    });
                // a thread that could not start dropped `busy` with its closure
                self.status = Some(match started {
                    Ok(_) => crate::tr!("{n}개 경로 복사", "Copied {n} path(s)"),
                    Err(e) => crate::tr!("클립보드 복사 실패: {e}", "Clipboard copy failed: {e}"),
                });
            }
        }
    }

    /// Ctrl+Q: show / hide the preview in the other panel's place.
    /// Ctrl+L: the active panel shows the next column set of `[columns]`
    /// (default, then each of `sets`, then the default again).
    fn cycle_columns(&mut self) {
        if self.mode == Mode::Dev {
            self.status = Some(
                crate::i18n::t(
                    "열 구성은 Classic 화면에서만 바뀜",
                    "Column sets only apply to the Classic screen",
                )
                .into(),
            );
            return;
        }
        let sets = &self.settings.columns;
        if sets.len() < 2 {
            self.status = Some(
                crate::i18n::t(
                    "다른 열 구성이 없음 (설정 [columns] sets 참고)",
                    "No other column set (see [columns] sets in the config)",
                )
                .into(),
            );
            return;
        }
        let (total, next) = (sets.len(), sets.next(self.active_panel().col_set));
        self.active_panel_mut().col_set = next;
        self.status = Some(crate::tr!(
            "열 구성 {}/{total}",
            "Column set {}/{total}",
            next + 1
        ));
    }

    fn toggle_quick_view(&mut self) {
        if self.mode == Mode::Dev {
            self.status = Some(
                crate::i18n::t(
                    "개발 모드는 이미 미리보기를 보여 줌",
                    "Dev mode already shows a preview",
                )
                .into(),
            );
            return;
        }
        self.quick_view = !self.quick_view;
        self.status = Some(if !self.quick_view {
            crate::i18n::t("빠른 보기 꺼짐", "Quick view off").into()
        } else if self.term_width < ui::QUICK_VIEW_MIN_WIDTH {
            crate::i18n::t(
                "빠른 보기 켜짐 (창이 좁아 넓힐 때까지 보이지 않음)",
                "Quick view on (hidden until the window is wider)",
            )
            .into()
        } else {
            crate::i18n::t("빠른 보기 켜짐", "Quick view on").into()
        });
        self.preview_refresh();
    }

    /// Run the queued edit: `suspend` leaves the TUI, calls the closure (which
    /// runs the editor) and re-enters; then the panels reload with the cursor
    /// kept on the edited file.
    pub fn run_edit(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let Some(job) = self.pending_edit.take() else {
            return;
        };
        let runner = Arc::clone(&self.editor_runner);
        let argv = job.argv;
        let remote = self.pending_remote_edit.take();
        let outcome = suspend(&mut || runner(&argv));
        let cwd = self.panels[job.panel].cwd.clone();
        if self.panels[1 - job.panel].cwd == cwd {
            self.reload_after_op(1 - job.panel, None);
        }
        let name = job.name.to_string_lossy().into_owned();
        if let Some(path) = self.viewer.as_ref().map(|v| v.path.clone()) {
            self.start_viewer_load(path); // show what the editor saved
        }
        self.reload_after_op(job.panel, Some(job.name));
        let edited = outcome.as_ref().is_ok_and(Result::is_ok);
        let mut status = match outcome {
            Ok(Ok(())) => crate::tr!("편집 완료: {name}", "Edited: {name}"),
            Ok(Err(msg)) => msg,
            Err(e) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
        };
        if let Some(ctx) = remote {
            // Even after an editor error the user may have saved: a worker
            // hashes the copy and uploads it if the content changed.
            let editor_status = std::mem::replace(
                &mut status,
                crate::tr!("변경 확인 중…: {name}", "Checking changes…: {name}"),
            );
            self.start_upload(ctx, name, edited, editor_status);
        }
        self.status = Some(status);
    }

    /// On a worker: hash the edited copy and, if the content changed, upload
    /// it. The temp dir goes away after a successful upload (or no change)
    /// and is kept (and reported) after a failure or an abandoned wait.
    fn start_upload(
        &mut self,
        ctx: RemoteEditCtx,
        name: String,
        edited: bool,
        editor_status: String,
    ) {
        let RemoteEditCtx {
            session,
            remote,
            copy,
        } = ctx;
        let EditCopy {
            dir,
            local,
            stamp,
            remote: remote_st,
        } = copy;
        let (tx, rx) = mpsc::channel();
        let abandon = Arc::new(AtomicBool::new(false));
        let (s2, r2, l2) = (Arc::clone(&session), remote.clone(), local.clone());
        let (up, ab) = (Arc::clone(&self.uploader), Arc::clone(&abandon));
        std::thread::spawn(move || {
            // no stamp (never for an edit): treat it as changed and upload
            let changed = stamp.map_or(Ok(true), |s| s.differs(&l2));
            let (result, unchanged) = match changed {
                Ok(false) => (Ok(()), true),
                Ok(true) => (up(&s2, &l2, &r2, &remote_st), false),
                Err(e) => (
                    Err(crate::tr!(
                        "편집한 파일을 읽을 수 없음: {e}",
                        "Cannot read edited file: {e}"
                    )),
                    false,
                ),
            };
            let kept = (result.is_err() || ab.load(Ordering::SeqCst)).then(|| {
                let _ = dir.keep();
                l2.clone()
            });
            let _ = tx.send(UploadDone {
                result,
                unchanged,
                kept,
            });
        });
        self.uploads.push(Upload {
            rx,
            name,
            session,
            remote,
            local,
            abandon,
            edited,
            editor_status,
        });
    }

    pub fn has_uploads(&self) -> bool {
        !self.uploads.is_empty()
    }

    /// Apply finished uploads; returns true when the screen changed.
    fn tick_uploads(&mut self) -> bool {
        let mut done = Vec::new();
        let mut pending = Vec::new();
        for u in std::mem::take(&mut self.uploads) {
            match u.rx.try_recv() {
                Ok(d) => done.push((u, d)),
                Err(TryRecvError::Empty) => pending.push(u),
                Err(TryRecvError::Disconnected) => {
                    let d = UploadDone {
                        result: Err(crate::i18n::t("업로드 중단됨", "Upload aborted").into()),
                        unchanged: false,
                        kept: Some(u.local.clone()),
                    };
                    done.push((u, d));
                }
            }
        }
        self.uploads = pending;
        let changed = !done.is_empty();
        for (u, d) in done {
            let Upload {
                name,
                session,
                remote,
                edited,
                editor_status,
                ..
            } = u;
            self.status = Some(match &d.result {
                Ok(()) if d.unchanged && edited => crate::tr!(
                    "편집 완료: {name} (변경 없음)",
                    "Edited: {name} (unchanged)"
                ),
                Ok(()) if d.unchanged => editor_status,
                Ok(()) => crate::tr!("편집 완료: {name} (업로드됨)", "Edited: {name} (uploaded)"),
                Err(e) => {
                    let kept = d
                        .kept
                        .as_ref()
                        .map(|k| crate::tr!(" · 임시 복사본: {}", " · temp copy: {}", k.display()))
                        .unwrap_or_default();
                    if let Some(k) = &d.kept {
                        self.failed_copies.push(crate::tr!(
                            "업로드 실패: {name}: {e}\n  편집한 복사본: {}\n  원격 대상: {}:{}",
                            "Upload failed: {name}: {e}\n  Edited copy: {}\n  Remote target: {}:{}",
                            k.display(),
                            session.target.host,
                            remote.display()
                        ));
                    }
                    crate::tr!(
                        "업로드 실패: {name}: {e}{kept}",
                        "Upload failed: {name}: {e}{kept}"
                    )
                }
            });
            let dir = remote.parent().map(Path::to_path_buf).unwrap_or_default();
            for i in 0..2 {
                let same = self.panels[i]
                    .location
                    .session()
                    .is_some_and(|s| Arc::ptr_eq(s, &session));
                if same && self.panels[i].cwd == dir {
                    self.reload_after_op(i, None);
                }
            }
            let viewing = self.viewer.as_ref().is_some_and(|v| v.path == remote)
                && self
                    .viewer_session
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(s, &session));
            if viewing && d.result.is_ok() {
                self.start_viewer_load(remote);
            }
        }
        changed
    }

    /// Wait (bounded) for uploads still running when the app quits. Every
    /// edit that did not reach the server (failed earlier, failed now, or
    /// still running when the wait expires) keeps its local copy; the report
    /// names the copy and the remote destination so the caller can print them
    /// once the terminal is restored.
    pub fn finish_uploads(&mut self, timeout: Duration) -> UploadReport {
        let deadline = Instant::now() + timeout;
        while self.has_uploads() && Instant::now() < deadline {
            self.tick_uploads();
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut notes = std::mem::take(&mut self.failed_copies);
        for u in &self.uploads {
            u.abandon.store(true, Ordering::SeqCst);
            notes.push(crate::tr!(
                "업로드가 끝나지 않음: {}\n  편집한 복사본: {}\n  원격 대상: {}:{}",
                "Upload not finished: {}\n  Edited copy: {}\n  Remote target: {}:{}",
                u.name,
                u.local.display(),
                u.session.target.host,
                u.remote.display()
            ));
        }
        UploadReport {
            failed: !notes.is_empty(),
            notes,
        }
    }

    /// The quit path of `main`: wait for uploads, print the report to `err`
    /// (call after the terminal is restored); `false` means an edit was not
    /// uploaded and the process should exit non-zero.
    pub fn quit_uploads(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let report = self.finish_uploads(timeout);
        for note in &report.notes {
            let _ = writeln!(err, "hdir: {note}");
        }
        !report.failed
    }

    /// F3: view the current file (directories and `..` do nothing).
    fn open_viewer(&mut self) {
        if self.active_panel().location.is_archive() {
            self.view_archive_entry();
            return;
        }
        if let Some(path) = self.current_file() {
            match self.active_panel().location.session().cloned() {
                Some(session) => self.view_remote(session, path),
                None => self.view_path(path),
            }
        }
    }

    /// The active panel's cursor entry when it is a file (not `..`/a dir).
    fn current_file(&self) -> Option<PathBuf> {
        let panel = self.active_panel();
        let e = panel.current()?;
        let is_dir = match e.kind {
            EntryKind::Parent | EntryKind::Dir => true,
            EntryKind::Symlink { target_is_dir } => target_is_dir,
            EntryKind::File => false,
        };
        (!is_dir).then(|| panel.cwd.join(&e.os_name))
    }

    /// F3 / Enter on a file inside an archive: a worker takes the start of
    /// the entry out to a temp file, reads it like any file, and removes it.
    fn view_archive_entry(&mut self) {
        let panel = self.active_panel();
        let (Some(e), Some(sess)) = (panel.current(), panel.location.archive().cloned()) else {
            return;
        };
        match e.kind {
            EntryKind::Parent | EntryKind::Dir => return,
            EntryKind::Symlink { .. } => {
                self.status =
                    Some(crate::i18n::t("링크는 열지 않음", "Links are not opened").into());
                return;
            }
            EntryKind::File => {}
        }
        let Some(inner) = crate::archive::inner_of(&panel.cwd, &sess.path) else {
            return;
        };
        let (name, shown) = (e.name.clone(), panel.cwd.join(&e.os_name));
        self.status = None;
        self.viewer_session = None;
        self.viewer_readonly = true;
        self.viewer = Some(Viewer::loading(shown));
        let (tx, rx) = mpsc::channel();
        let loader = Arc::clone(&self.viewer_loader);
        std::thread::spawn(move || {
            // one byte more than the viewer shows: it marks the cut
            let max = preview::Limits::VIEWER.max_bytes as u64 + 1;
            let never = std::sync::atomic::AtomicBool::new(false);
            let _ = tx.send(archive_entry_preview(
                &sess, &inner, &name, &loader, max, &never,
            ));
        });
        self.viewer_load = Some(ViewerLoad { rx });
    }

    fn view_path(&mut self, path: PathBuf) {
        self.status = None;
        self.viewer_session = None;
        self.viewer_readonly = false;
        self.viewer = Some(Viewer::loading(path.clone()));
        self.start_viewer_load(path);
    }

    /// F3 on a remote file: read its head over ssh.
    fn view_remote(&mut self, session: Arc<RemoteSession>, path: PathBuf) {
        self.status = None;
        self.viewer_readonly = false;
        self.viewer_session = Some(session);
        self.viewer = Some(Viewer::loading(path.clone()));
        self.start_viewer_load(path);
    }

    /// Read `path` for the open viewer on a worker; replaces (abandons) any
    /// load still running.
    fn start_viewer_load(&mut self, path: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let loader = Arc::clone(&self.viewer_loader);
        let session = self.viewer_session.clone();
        std::thread::spawn(move || {
            let preview = match session {
                Some(s) => remote_ops::preview(&s, &path, preview::Limits::VIEWER),
                None => loader(&path),
            };
            let _ = tx.send(preview);
        });
        self.viewer_load = Some(ViewerLoad { rx });
    }

    fn close_viewer(&mut self) {
        self.viewer = None;
        self.viewer_readonly = false;
        self.viewer_session = None;
        self.viewer_load = None; // abandon: the worker's send just fails
    }

    /// Apply a finished viewer load; returns true when the screen changed.
    fn tick_viewer_load(&mut self) -> bool {
        let Some(load) = self.viewer_load.as_ref() else {
            return false;
        };
        let preview = match load.rx.try_recv() {
            Ok(p) => p,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Preview::Error(crate::i18n::t("읽기 중단됨", "Read aborted").into())
            }
        };
        self.viewer_load = None;
        match self.viewer.as_mut() {
            Some(v) => {
                v.set_preview(preview);
                true
            }
            None => false,
        }
    }

    // ---- extension associations (HDIR-28/29) ----

    /// Enter on a file: its rule, else text -> viewer / other -> system opener.
    fn activate_file(&mut self, path: PathBuf) {
        let Some(name) = path.file_name() else {
            return;
        };
        if self.active_panel().location.is_archive() {
            self.view_archive_entry();
            return;
        }
        let session = self.active_panel().location.session().cloned();
        let rule = self.settings.assoc.find(name).cloned();
        let mut note = None;
        // an archive opens as a folder, unless the user made a rule for it
        if rule.is_none()
            && let Some(kind) = crate::archive::kind_of(&name.to_string_lossy())
        {
            if session.is_none() {
                self.open_archive(path, kind);
                return;
            }
            let said: String = crate::i18n::t(
                "원격 압축 파일 탐색은 아직 지원하지 않음 (로컬만)",
                "Browsing archives is local-only for now",
            )
            .into();
            self.status = Some(said.clone());
            note = Some(said);
        }
        if let Some(rule) = rule {
            match session {
                Some(s) => self.start_remote_fetch(s, path, FetchPurpose::Rule(rule)),
                None => {
                    self.run_rule(&rule, path);
                }
            }
            return;
        }
        self.probe_gen += 1;
        let req = ProbeReq {
            id: self.probe_gen,
            path,
            active: self.active,
            cwd: self.active_panel().cwd.clone(),
            session,
            note,
        };
        if self.probe.is_some() {
            // One probe at a time: the newest request replaces any waiting one.
            self.probe_next = Some(req);
        } else {
            self.start_probe(req);
        }
    }

    /// Open the archive file `path` in the active panel as a folder.
    fn open_archive(&mut self, path: PathBuf, kind: crate::archive::Kind) {
        self.invalidate_probe();
        self.status = None;
        let id = self.next_id();
        let req = self.active_panel_mut().begin_open_archive(id, path, kind);
        self.dispatch(self.active, req);
    }

    /// Drop every pending text probe's result (a newer action took over).
    fn invalidate_probe(&mut self) {
        self.probe_gen += 1;
        self.probe_next = None;
    }

    fn start_probe(&mut self, req: ProbeReq) {
        let (tx, rx) = mpsc::channel();
        let probe = Arc::clone(&self.text_probe);
        let target = req.path.clone();
        let session = req.session.clone();
        let spawned = std::thread::Builder::new()
            .name("hdir-probe".into())
            .spawn(move || {
                let _ = tx.send(match session {
                    Some(s) => remote_ops::probe_text(&s, &target),
                    None => probe(&target),
                });
            });
        match spawned {
            Ok(_) => self.probe = Some(ProbeLoad { rx, req }),
            Err(e) => {
                self.status = Some(crate::tr!(
                    "오류: 파일 형식 확인 실패: {e}",
                    "Error: file type check failed: {e}"
                ))
            }
        }
    }

    /// Whether the UI is still where `req` was made.
    fn probe_state_holds(&self, req: &ProbeReq) -> bool {
        req.id == self.probe_gen
            && self.dialog.is_none()
            && self.screen.is_none()
            && self.viewer.is_none()
            && self.menu.is_none()
            && self.active == req.active
            && self.panels[req.active].cwd == req.cwd
            && match (self.panels[req.active].location.session(), &req.session) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
    }

    /// Apply a finished text probe; true when the screen changed.
    fn tick_probe(&mut self) -> bool {
        let Some(load) = self.probe.as_ref() else {
            return false;
        };
        let result = match load.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Err(crate::i18n::t("파일 형식 확인 실패", "File type check failed").into())
            }
        };
        let Some(load) = self.probe.take() else {
            return false;
        };
        let mut changed = false;
        if self.probe_state_holds(&load.req) {
            changed = true;
            let path = load.req.path;
            let session = load.req.session;
            let note = load.req.note;
            match result {
                Ok(is_text) => match (assoc::default_action(is_text), session) {
                    (DefaultAction::View, None) => self.view_path(path),
                    (DefaultAction::View, Some(s)) => self.view_remote(s, path),
                    (DefaultAction::OpenWithSystem, None) => {
                        self.run_system(path);
                    }
                    (DefaultAction::OpenWithSystem, Some(s)) => {
                        self.start_remote_fetch(s, path, FetchPurpose::System);
                    }
                },
                Err(e) if e == remote_ops::special_file() => self.status = Some(e),
                Err(e) => {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    self.status = Some(crate::tr!("오류: {name}: {e}", "Error: {name}: {e}"));
                }
            }
            if let Some(note) = note {
                self.status = Some(match self.status.take() {
                    Some(s) => format!("{note} · {s}"),
                    None => note,
                });
            }
        }
        if let Some(next) = self.probe_next.take()
            && next.id == self.probe_gen
        {
            self.start_probe(next);
            changed = true;
        }
        changed
    }

    /// Returns whether a program was queued or started.
    fn run_rule(&mut self, rule: &AssocRule, path: PathBuf) -> bool {
        let cwd = self.run_cwd(&path);
        match assoc::plan_run(rule, &path, &cwd, &self.shell) {
            Ok((plan, mode)) => self.launch(plan, mode, rule.cmd.clone(), &path, cwd),
            Err(e) => {
                self.status = Some(e);
                false
            }
        }
    }

    fn run_system(&mut self, path: PathBuf) -> bool {
        let cwd = self.run_cwd(&path);
        match assoc::system_opener_argv(&path) {
            Ok(argv) => self.launch(
                argv.into(),
                RunMode::Background,
                assoc::system_opener().into(),
                &path,
                cwd,
            ),
            Err(e) => {
                self.status = Some(e);
                false
            }
        }
    }

    /// Programs run in the directory holding the file (the active panel's cwd).
    fn run_cwd(&self, path: &Path) -> PathBuf {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| self.active_panel().cwd.clone(), Path::to_path_buf)
    }

    fn launch(
        &mut self,
        plan: assoc::Plan,
        mode: RunMode,
        label: String,
        path: &Path,
        cwd: PathBuf,
    ) -> bool {
        let name = path.file_name().map(OsString::from).unwrap_or_default();
        if mode == RunMode::Background {
            // spawn() and a script in a slow temp folder can take long (PATH
            // search, a hung mount): keep them off the UI thread and report through `tick`.
            let launcher = Arc::clone(&self.launcher);
            let tx = self.spawn_tx.clone();
            let shown = name.to_string_lossy().into_owned();
            let err_label = label.clone();
            let spawned = std::thread::Builder::new()
                .name("hdir-spawn".into())
                .spawn(move || {
                    let started = plan.prepare().and_then(|(argv, script)| {
                        let (tx, label, left) = (tx.clone(), err_label.clone(), script.clone());
                        let on_exit = move |code: Option<i32>| {
                            assoc::remove_script(left);
                            // a background program has no screen to say it on
                            if let Some(e) = code.and_then(assoc::guard_msg) {
                                let _ = tx
                                    .send(crate::tr!("오류: {label}: {e}", "Error: {label}: {e}"));
                            }
                        };
                        launcher
                            .spawn_watched(&argv, &cwd, Box::new(on_exit))
                            .inspect_err(|_| assoc::remove_script(script))
                    });
                    let msg = match started {
                        Ok(()) => crate::tr!("실행: {shown}", "Run: {shown}"),
                        Err(e) => crate::tr!("오류: {err_label}: {e}", "Error: {err_label}: {e}"),
                    };
                    let _ = tx.send(msg);
                });
            if let Err(e) = spawned {
                self.status = Some(crate::tr!("오류: {label}: {e}", "Error: {label}: {e}"));
                return false;
            }
            return true;
        }
        self.status = None;
        self.pending_run = Some(RunJob {
            plan,
            cwd,
            mode,
            panel: self.active,
            name,
            label,
            temp: None,
        });
        true
    }

    fn run_choice(
        &mut self,
        choice: &OpenChoice,
        path: PathBuf,
        session: Option<Arc<RemoteSession>>,
    ) {
        match (choice, session) {
            (OpenChoice::Rule(rule), None) => {
                self.run_rule(rule, path);
            }
            (OpenChoice::Rule(rule), Some(s)) => {
                self.start_remote_fetch(s, path, FetchPurpose::Rule(rule.clone()));
            }
            (OpenChoice::System, None) => {
                self.run_system(path);
            }
            (OpenChoice::System, Some(s)) => {
                self.start_remote_fetch(s, path, FetchPurpose::System);
            }
            (OpenChoice::Viewer, None) => self.view_path(path),
            (OpenChoice::Viewer, Some(s)) => self.view_remote(s, path),
        }
    }

    /// Shift+Enter / Ctrl+O / F9 item: choose how to open the current file.
    fn open_with_menu(&mut self) {
        self.status = None;
        self.invalidate_probe();
        let Some(path) = self.current_file() else {
            self.status = Some(crate::i18n::t("파일을 선택하세요", "Select a file").into());
            return;
        };
        let mut items = Vec::new();
        let mut choices = Vec::new();
        if let Some(name) = path.file_name() {
            for rule in self.settings.assoc.candidates(name) {
                items.push(rule.name.clone().unwrap_or_else(|| rule.cmd.clone()));
                choices.push(OpenChoice::Rule(rule.clone()));
            }
        }
        items.push(crate::i18n::t("시스템 기본 프로그램", "System default program").into());
        choices.push(OpenChoice::System);
        items.push(crate::i18n::t("뷰어(F3)", "Viewer (F3)").into());
        choices.push(OpenChoice::Viewer);
        self.menu = Some(OpenMenu {
            menu: Menu::new(
                crate::i18n::t("연결 프로그램 선택", "Choose program"),
                items,
                0,
            ),
            kind: MenuKind::OpenWith {
                path,
                choices,
                session: self.active_panel().location.session().cloned(),
            },
        });
    }

    pub fn has_pending_run(&self) -> bool {
        self.pending_run.is_some()
    }

    /// Run the queued association program: `suspend` leaves the TUI, calls the
    /// closure (which runs the program, and for `wait` rules reads a key) and
    /// re-enters; then the panels showing that directory reload.
    pub fn run_pending(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let Some(job) = self.pending_run.take() else {
            return;
        };
        let launcher = Arc::clone(&self.launcher);
        let wait = job.mode == RunMode::Wait;
        let outcome = suspend(&mut || {
            // nothing ran: no output to wait for
            let (argv, script) = match job.plan.clone().prepare() {
                Ok(a) => a,
                Err(e) => return Err(e),
            };
            let r = launcher.run(&argv, &job.cwd).map_err(|e| {
                let guard = crate::launcher::exit_code_of(&e).and_then(assoc::guard_msg);
                guard.map_or(e, str::to_string)
            });
            assoc::remove_script(script);
            if wait {
                launcher.wait_key();
            }
            r
        });
        for i in 0..2 {
            if self.panels[i].cwd == job.cwd {
                let focus = (i == job.panel).then(|| job.name.clone());
                self.reload_after_op(i, focus);
            }
        }
        let name = job.name.to_string_lossy();
        self.status = Some(match outcome {
            Ok(Ok(())) => crate::tr!("실행 완료: {name}", "Finished: {name}"),
            Ok(Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", job.label),
            Err(e) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
        });
    }

    /// F1 inside the viewer: help for the viewer keys only.
    fn open_viewer_help(&mut self) {
        let lines = screen::help_lines_for(&self.settings.keymap, &[Context::Viewer]);
        self.open_screen(crate::i18n::t("도움말 (뷰어)", "Help (viewer)"), lines);
    }

    fn handle_viewer_key(&mut self, key: KeyEvent) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        if v.input.is_some() {
            v.input_key(key);
            return;
        }
        let Some(action) = self.settings.keymap.lookup(Context::Viewer, &key) else {
            return;
        };
        match action {
            Action::Edit if self.viewer_readonly => self.status = Some(archive_read_only()),
            Action::Edit if self.viewer_session.is_some() => {
                let path = v.path.clone();
                if let Some(session) = self.viewer_session.clone() {
                    self.start_remote_fetch(session, path, FetchPurpose::Edit);
                }
            }
            Action::Edit => {
                let path = v.path.clone();
                self.queue_edit(&path);
            }
            Action::Help => self.open_viewer_help(),
            _ if v.apply(action) => self.close_viewer(),
            _ => {}
        }
    }

    /// Something runs or waits: what changes files in place (rename, undo,
    /// restore, remote ops) is refused until it is over.
    fn busy(&self) -> bool {
        self.job.is_some() || self.task.is_some() || self.queue.active() > 0
    }

    fn open_transfer(&mut self, kind: JobKind) {
        let names = self.selected_or_current();
        if names.is_empty() {
            return;
        }
        if self.active_panel().location.is_archive() && self.other_panel().location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "압축 파일에서 원격 패널로는 복사할 수 없음",
                    "Cannot copy from an archive to a remote panel",
                )
                .into(),
            );
            return;
        }
        let dead = [self.active_panel(), self.other_panel()]
            .iter()
            .any(|p| p.location.session().is_some_and(|s| !s.is_alive()));
        if dead {
            self.status = Some(disconnected_msg().into());
            return;
        }
        let cwd = self.active_panel().cwd.clone();
        let sources: Vec<PathBuf> = names.iter().map(|n| cwd.join(n)).collect();
        let title = match kind {
            JobKind::Copy => crate::i18n::t("복사", "Copy"),
            JobKind::Move => crate::i18n::t("이동", "Move"),
        };
        let initial = self.other_panel().cwd.to_string_lossy().into_owned();
        // the prompt names what it will take: the selection may have been
        // given back to the panel, away from the cursor
        // a long name gives way, so "→ target path" always shows
        let first = ui::fit_width(&names[0].to_string_lossy(), 20)
            .trim_end()
            .to_string();
        let prompt = if names.len() == 1 {
            crate::tr!("{first} → 대상 경로:", "{first} → target path:")
        } else {
            let n = names.len();
            crate::tr!(
                "{n}개 ({first} 외) → 대상 경로:",
                "{n} items ({first} and more) → target path:"
            )
        };
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(title, &prompt, &initial),
            PendingAction::Transfer { kind, sources, at },
        ));
    }

    fn panels_at(&self) -> PanelsAt {
        let one = |p: &Panel| {
            let server = p.location.session().map(|s| Arc::as_ptr(s) as usize);
            (server, p.cwd.clone())
        };
        PanelsAt {
            active: self.active,
            at: [one(&self.panels[0]), one(&self.panels[1])],
        }
    }

    fn start_job(&mut self, kind: JobKind, sources: Vec<PathBuf>, input: &str) {
        // Only reject empty input; surrounding spaces may be part of a real name.
        // Whether the folder exists is checked by the worker (no IO here).
        if input.is_empty() {
            self.status =
                Some(crate::i18n::t("오류: 대상 폴더 없음", "Error: target folder missing").into());
            return;
        }
        if let Location::Archive(sess) = self.active_panel().location.clone() {
            self.start_extract(sess, &sources, input);
            return;
        }
        let src_loc = self.active_panel().location.clone();
        let dst_loc = self.other_panel().location.clone();
        let (what, to) = if src_loc.is_remote() || dst_loc.is_remote() {
            // With a remote side the destination is on the other panel's
            // host, so a relative path starts from the other panel.
            let other = &self.other_panel().cwd;
            let dest_dir = match dst_loc {
                Location::Local | Location::Archive(_) => resolve_dest(input, other),
                Location::Remote(_) => other.join(input),
            };
            let local_source = !src_loc.is_remote();
            let side = |l: Location| match l {
                Location::Local | Location::Archive(_) => transfer::Side::Local,
                Location::Remote(s) => transfer::Side::Remote(s),
            };
            let to = dest_dir.to_string_lossy().into_owned();
            let spec = transfer::TransferSpec {
                kind,
                src: side(src_loc),
                src_dir: self.active_panel().cwd.clone(),
                names: sources
                    .iter()
                    .filter_map(|p| p.file_name().map(OsString::from))
                    .collect(),
                dst: side(dst_loc),
                dest_dir,
                trash: Arc::clone(&self.trash),
            };
            // a remote source cannot be looked at without asking the host
            let expect = if local_source {
                self.expected_kinds(&sources)
            } else {
                Vec::new()
            };
            (What::Transfer { spec, expect }, to)
        } else {
            let spec = JobSpec {
                kind,
                sources: sources.clone(),
                dest_dir: resolve_dest(input, &self.active_panel().cwd),
            };
            let to = spec.dest_dir.to_string_lossy().into_owned();
            let expect = self.expected_kinds(&sources);
            (What::Local { spec, expect }, to)
        };
        let tkind = match kind {
            JobKind::Copy => tasks::Kind::Copy,
            JobKind::Move => tasks::Kind::Move,
        };
        let from = sources_label(&sources);
        self.enqueue(Plan::new(tkind, from, to, sources, what, kind));
    }

    /// Which of `sources` (paths in the active panel's folder) the listing
    /// has, with their entries. One pass over the listing, not one per source.
    fn listed<'a>(&'a self, sources: &'a [PathBuf]) -> Vec<(&'a PathBuf, &'a crate::panel::Entry)> {
        let panel = self.active_panel();
        let listing = if panel.all.is_empty() {
            &panel.entries
        } else {
            &panel.all
        };
        let mut by_name: HashMap<&OsStr, &crate::panel::Entry> =
            HashMap::with_capacity(listing.len());
        for e in listing {
            by_name.entry(e.os_name.as_os_str()).or_insert(e);
        }
        sources
            .iter()
            .filter(|p| p.parent() == Some(panel.cwd.as_path()))
            .filter_map(|p| Some((p, *by_name.get(p.file_name()?)?)))
            .collect()
    }

    /// What each of `sources` (paths in the active panel's folder) looked
    /// like in the listing: kind, size and time. A delete that waited
    /// compares it with the disk when it starts. Memory only, no disk access.
    fn expected_stamps(&self, sources: &[PathBuf]) -> Vec<(PathBuf, tasks::Stamp)> {
        self.listed(sources)
            .into_iter()
            .filter_map(|(p, e)| {
                let kind = match e.kind {
                    EntryKind::Dir => SrcKind::Dir,
                    EntryKind::Symlink { .. } => SrcKind::Link,
                    EntryKind::File => SrcKind::File,
                    EntryKind::Parent => return None,
                };
                let stamp = tasks::Stamp {
                    kind,
                    size: e.size,
                    mtime: e.modified,
                };
                Some((p.clone(), stamp))
            })
            .collect()
    }

    /// What each of `sources` (paths in the active panel's folder) is in the
    /// listing the user is looking at: the job checks it again when it
    /// starts after having waited. Memory only, no disk access.
    fn expected_kinds(&self, sources: &[PathBuf]) -> Vec<(PathBuf, SrcKind)> {
        self.listed(sources)
            .into_iter()
            .filter_map(|(p, e)| {
                let kind = match e.kind {
                    EntryKind::Dir => SrcKind::Dir,
                    EntryKind::Symlink { .. } => SrcKind::Link,
                    EntryKind::File => SrcKind::File,
                    EntryKind::Parent => return None,
                };
                Some((p.clone(), kind))
            })
            .collect()
    }

    /// Put a confirmed local delete in the line.
    fn queue_trash(&mut self, paths: Vec<PathBuf>, asked: bool) {
        let expect = self.expected_stamps(&paths);
        let from = sources_label(&paths);
        let to = crate::i18n::t("휴지통", "Trash").to_string();
        let blockers = if asked {
            Vec::new()
        } else {
            self.queue.problem_reals()
        };
        let what = What::Trash {
            paths: paths.clone(),
            expect,
            blockers,
        };
        self.enqueue(Plan::new(
            tasks::Kind::Trash,
            from,
            to,
            paths,
            what,
            JobKind::Copy,
        ));
    }

    /// The question for a delete of `paths` when a finished job that did not
    /// end cleanly on them is still listed.
    fn earlier_problem(&self, paths: &[PathBuf], host: Option<&str>) -> Option<Vec<String>> {
        let j = self.queue.finished_problem_on(paths, host)?;
        let why = j.note.clone().unwrap_or_default();
        Some(vec![
            crate::tr!(
                "작업 #{}({} {})이 끝나지 않았음:",
                "Job #{} ({} {}) did not finish:",
                j.id,
                j.meta.kind.label(),
                ui::tail_width(&j.meta.from, 30)
            ),
            why.chars().take(120).collect(),
            crate::i18n::t(
                "그래도 지우시겠습니까? (원본이 남아 있어야 할 수 있음)",
                "Delete anyway? (the original may be all that is left)",
            )
            .to_string(),
        ])
    }

    /// The second question: Cancel is the default, so a double Enter on F8
    /// never passes both.
    fn ask_again_dialog(msg: Vec<String>) -> Dialog {
        Dialog::choice_with_default(
            crate::i18n::t("앞 작업이 끝나지 않음", "An earlier job did not finish"),
            msg,
            vec![
                crate::i18n::t("취소", "Cancel").to_string(),
                crate::i18n::t("지움", "Delete").to_string(),
            ],
            0,
        )
    }

    fn run_remote_delete(
        &mut self,
        panel: usize,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        names: Vec<OsString>,
    ) {
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let paths: Vec<PathBuf> = names.iter().map(|n| cwd.join(n)).collect();
        let dir = cwd.clone();
        self.task = Some(BgTask::spawn(
            BgKind::RemoteDelete { panel, cwd, paths },
            move || BgResult::RemoteDelete(remote_ops::delete(&session, &dir, &names)),
        ));
        self.status = Some(crate::i18n::t("영구 삭제 중…", "Deleting permanently…").into());
    }

    /// Put a confirmed job in the line; it starts now when nothing is ahead.
    fn enqueue(&mut self, mut plan: Plan) {
        if self.queue.is_full() {
            self.status = Some(line_full());
            return;
        }
        let at = self.panels_at();
        let (src_panel, src_at) = if plan.own_folder {
            (self.active, at.at[self.active].clone())
        } else {
            (0, (None, PathBuf::new()))
        };
        // the items leave the selection now; they come back if the job fails
        if plan.own_folder {
            let from = plan.selected.as_deref().unwrap_or(&plan.meta.paths);
            plan.meta.selection = self.take_selection(src_panel, &src_at, from);
        }
        let queued = Queued {
            what: plan.what,
            kind: plan.kind,
            src_panel,
            src_at,
        };
        let name = plan.meta.kind.label();
        // links and `..` in the paths are resolved on a worker (a hung mount
        // must not stop the UI): until then the job counts as overlapping
        // anything, which only ever holds more
        let local = queued.src_at.0.is_none();
        let paths = plan.meta.paths.clone();
        if local {
            plan.meta.real = tasks::Real::Pending;
        }
        let e = self.queue.enqueue(plan.meta, queued);
        if local {
            let (tx, rx) = mpsc::channel();
            let work = move || {
                let _ = tx.send(tasks::resolve(&paths));
            };
            // tests resolve at once: no timing to wait on
            #[cfg(test)]
            work();
            #[cfg(not(test))]
            std::thread::spawn(work);
            self.resolving.push((e.id, rx));
            self.take_resolved();
        }
        self.pump_queue();
        if self.queue.position(e.id).is_none() && self.job.as_ref().is_some_and(|j| j.id == e.id) {
            self.ask_fresh = Some(e.id);
        }
        if let Some(n) = self.queue.position(e.id) {
            self.queue.set_waited(e.id);
            self.status = Some(crate::tr!(
                "대기열에 넣음: {name} (앞에 {}개, 대기 {n}번째) · 목록 {}",
                "Queued: {name} ({} ahead, waiting #{n}) · list {}",
                e.ahead,
                self.job_list_keys()
            ));
        }
    }

    /// Resolved paths that came back from the workers go to their jobs.
    fn take_resolved(&mut self) {
        let queue = &mut self.queue;
        self.resolving.retain(|(id, rx)| match rx.try_recv() {
            Ok(real) => {
                queue.set_real(*id, real);
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                queue.set_real(*id, tasks::Real::Unknown);
                false
            }
        });
    }

    /// Take the selected names among `paths` (in the folder `at`) out of the
    /// selection; they are given back if the job does not finish them.
    fn take_selection(
        &mut self,
        panel: usize,
        at: &(Option<usize>, PathBuf),
        paths: &[PathBuf],
    ) -> Option<tasks::SelectionBack> {
        let p = &mut self.panels[panel];
        let names: Vec<OsString> = paths
            .iter()
            .filter(|q| q.parent() == Some(at.1.as_path()))
            .filter_map(|q| q.file_name())
            .filter(|n| p.selected.remove(*n))
            .map(OsString::from)
            .collect();
        (!names.is_empty()).then(|| tasks::SelectionBack {
            panel,
            server: at.0,
            cwd: at.1.clone(),
            names,
        })
    }

    /// Select the items of job `id` again, except those in `done`: only when
    /// the panel is still in that folder on that host and nothing else has
    /// been selected since.
    fn give_back_selection(&mut self, id: JobId, done: &[PathBuf]) {
        let Some(sel) = self.queue.get(id).and_then(|j| j.meta.selection.clone()) else {
            return;
        };
        if self.panels_at().at[sel.panel] != (sel.server, sel.cwd.clone()) {
            return;
        }
        let panel = &mut self.panels[sel.panel];
        if !panel.selected.is_empty() {
            return;
        }
        let finished: std::collections::HashSet<&OsStr> =
            done.iter().filter_map(|p| p.file_name()).collect();
        for n in sel.names {
            if !finished.contains(n.as_os_str()) {
                panel.selected.insert(n);
            }
        }
    }

    /// The question of the running job waits for the user: say how to open it.
    fn ask_notice(&self) -> Option<String> {
        let job = self.job.as_ref()?;
        if self.pending_conflict.is_none() && self.pending_large.is_none() {
            return None;
        }
        Some(crate::tr!(
            "작업 #{} 답 대기: {} · F9 메뉴",
            "Job #{} needs an answer: {} · F9 menu",
            job.id,
            self.job_list_keys()
        ))
    }

    /// The status line with the waiting-question notice: a fresh message
    /// keeps its place and the notice is appended (the message gives way when
    /// both do not fit); with no message the notice stands alone.
    fn status_with_notice(&self, status: Option<&str>) -> Option<String> {
        use unicode_width::UnicodeWidthStr;
        let Some(notice) = self.ask_notice() else {
            return status.map(str::to_string);
        };
        let Some(msg) = status.filter(|m| !m.is_empty()) else {
            return Some(notice);
        };
        let avail = usize::from(self.term_width).saturating_sub(1);
        let room = avail.saturating_sub(notice.width() + 3);
        if room < 8 {
            return Some(notice);
        }
        let cut = ui::fit_width(msg, room);
        Some(format!("{} · {notice}", cut.trim_end()))
    }

    /// The keys that open the job list, for messages.
    fn job_list_keys(&self) -> String {
        let keys: Vec<String> = self
            .settings
            .keymap
            .keys_for(Context::Panel, Action::JobList)
            .iter()
            .map(|k| k.to_string())
            .collect();
        if keys.is_empty() {
            "(F9)".to_string()
        } else {
            keys.join("/")
        }
    }

    /// Start the next waiting job when nothing runs. Called wherever a slot
    /// may have become free: a job ended, a task ended, a job was added.
    fn pump_queue(&mut self) {
        self.fail_dead_waiting();
        while !self.quitting && self.job.is_none() && self.task.is_none() {
            let Some(start) = self.queue.next_start() else {
                break;
            };
            self.start_queued(start);
        }
    }

    /// Waiting jobs that need a server whose connection dropped fail now,
    /// saying so; they never run against another host.
    fn fail_dead_waiting(&mut self) {
        let (failed, held) = self.queue.fail_waiting_where(|q| {
            q.dead_server().map(|name| {
                crate::tr!(
                    "서버 연결이 끊겨 시작하지 않음: {name}",
                    "Not started, connection lost: {name}"
                )
            })
        });
        for id in failed.iter().chain(held.iter()) {
            self.give_back_selection(*id, &[]);
        }
        if !failed.is_empty() {
            let mut status = crate::tr!(
                "서버 연결이 끊겨 대기 작업 {}개가 실패함 (Alt+J)",
                "Connection lost: {} waiting jobs failed (Alt+J)",
                failed.len()
            );
            if !held.is_empty() {
                status.push_str(&held_note(held.len()));
            }
            self.status = Some(status);
        }
    }

    /// Spawn the worker of a job that just left the line.
    fn start_queued(&mut self, start: tasks::Start<Queued>) {
        let tasks::Start {
            id,
            spec: q,
            waited,
        } = start;
        if let Some(name) = q.dead_server() {
            let note = crate::tr!(
                "서버 연결이 끊겨 시작하지 않음: {name}",
                "Not started, connection lost: {name}"
            );
            self.status = Some(note.clone());
            let held = self.queue.finish(id, tasks::State::Failed, Some(note));
            self.give_back_selection(id, &[]);
            for h in held {
                self.give_back_selection(h, &[]);
            }
            return;
        }
        let Queued {
            what,
            kind,
            src_panel,
            src_at,
            ..
        } = q;
        let running = |handle: JobHandle| RunningJob {
            handle,
            view: ProgressView::new(kind),
            kind,
            id,
            cancelling: false,
            src_panel,
            src_cwd: src_at.1.clone(),
            src_server: src_at.0,
        };
        // A job that never waited runs on what the user just confirmed; one
        // that waited first checks the sources are still what was picked.
        let checked = |expect: Vec<(PathBuf, SrcKind)>| if waited { expect } else { Vec::new() };
        match what {
            What::Local { spec, expect } => {
                let expect = checked(expect);
                let h = if expect.is_empty() {
                    JobHandle::spawn(spec)
                } else {
                    JobHandle::spawn_checked(spec, expect)
                };
                self.job = Some(running(h));
            }
            What::Transfer { spec, expect } => {
                let expect = checked(expect);
                let h = if expect.is_empty() {
                    JobHandle::spawn_transfer(spec)
                } else {
                    JobHandle::spawn_transfer_checked(spec, expect)
                };
                self.job = Some(running(h));
            }
            What::Extract(spec) => {
                self.job = Some(running(JobHandle::spawn_extract(spec)));
            }
            What::Batches(batches) => {
                self.job = Some(running(JobHandle::spawn_batches(batches)));
            }
            What::Trash {
                paths,
                expect,
                blockers,
            } => {
                // a delete that waited compares size and time too
                let expect = if waited { expect } else { Vec::new() };
                let trash = Arc::clone(&self.trash);
                self.task_job = Some(id);
                self.task = Some(BgTask::spawn(BgKind::Trash, move || {
                    // links and `..` are resolved here, off the UI thread
                    let stopped = tasks::blocked_by(&paths, &blockers);
                    let stopped_paths: std::collections::HashSet<&PathBuf> =
                        stopped.iter().map(|(p, _)| p).collect();
                    let live: Vec<PathBuf> = paths
                        .iter()
                        .filter(|p| !stopped_paths.contains(p))
                        .cloned()
                        .collect();
                    let mut done = trash::delete_checked(&*trash, &live, &expect);
                    for (p, why) in stopped {
                        done.results.push((p, Err(why)));
                    }
                    BgResult::Trash(done)
                }));
                self.status =
                    Some(crate::i18n::t("휴지통으로 이동 중…", "Moving to trash…").into());
            }
        }
    }

    /// F5 in an archive panel: take `sources` (names in the panel's folder)
    /// out into the folder `input` on a worker.
    fn start_extract(
        &mut self,
        session: Arc<crate::archive_io::ArchiveSession>,
        sources: &[PathBuf],
        input: &str,
    ) {
        let (cwd, other) = (self.active_panel().cwd.clone(), self.other_panel());
        if !matches!(other.location, Location::Local) {
            self.status = Some(archive_unsupported());
            return;
        }
        let dest_dir = resolve_dest(input, &other.cwd);
        let Some(inner) = crate::archive::inner_of(&cwd, &session.path) else {
            return;
        };
        let names = sources
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        let spec = ExtractSpec {
            session,
            inner,
            names,
            dest_dir,
            src_cwd: cwd,
            ask_bytes: self.archive_ask_bytes,
        };
        // the worker plans it, and asks when it is big, before writing
        self.begin_extract(spec, sources);
    }

    /// "It is big, go on?" The default is to stop: the question may come
    /// long after it was confirmed, so a stray Enter must not start it.
    fn large_dialog(bytes: u64, job: &str) -> (Dialog, PendingAction) {
        (
            Dialog::choice_with_default(
                crate::i18n::t("큰 압축 풀기", "Large extraction"),
                vec![
                    crate::tr!(
                        "풀면 {} 가 됩니다. 계속할까요?",
                        "This takes {} when extracted. Go on?",
                        ui::human_size(bytes)
                    ),
                    job.to_string(),
                ],
                ["Go on", "Cancel"].map(String::from).to_vec(),
                1,
            ),
            PendingAction::ExtractLarge,
        )
    }

    fn begin_extract(&mut self, spec: ExtractSpec, sources: &[PathBuf]) {
        let from = format!(
            "{} · {}",
            spec.session
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            sources_label(sources)
        );
        let to = spec.dest_dir.to_string_lossy().into_owned();
        let paths = vec![spec.session.path.clone()];
        self.enqueue(
            Plan::new(
                tasks::Kind::Extract,
                from,
                to,
                paths,
                What::Extract(spec),
                JobKind::Copy,
            )
            .taking(sources),
        );
    }

    fn next_id(&mut self) -> u64 {
        self.next_load_id += 1;
        self.next_load_id
    }

    /// Hand a panel's pending load request to the background loader.
    fn dispatch(&mut self, idx: usize, req: LoadRequest) {
        let hidden = self.panels[idx].show_hidden;
        // Local panels use the loader's default reader; remote ones list over
        // ssh, archives from their entry list. A request may read from
        // another place than the panel is in now (into or out of an archive).
        let from = req
            .location
            .clone()
            .unwrap_or_else(|| self.panels[idx].location.clone());
        let vfs = (!matches!(from, Location::Local)).then(|| from.vfs());
        self.loader.request_vfs(idx, req.id, req.dir, hidden, vfs);
    }

    /// Start an async reload of panel `idx` (cursor on `focus` if given).
    fn reload_panel(&mut self, idx: usize, focus: Option<OsString>) {
        let id = self.next_id();
        let req = self.panels[idx].begin_reload(id, focus);
        self.dispatch(idx, req);
    }

    /// Apply finished directory loads; returns true when anything changed.
    fn drain_loads(&mut self) -> bool {
        let mut changed = false;
        for res in self.loader.try_results() {
            let id = res.id;
            let Some(idx) = self
                .panels
                .iter()
                .position(|p| p.loading.as_ref().is_some_and(|r| r.id == id))
            else {
                continue; // superseded
            };
            let kind = self.panels[idx].loading.as_ref().map(|r| r.kind);
            // `cd -` needs a real folder, not a path inside an archive
            let before_real = self.panels[idx].real_cwd();
            if self.panels[idx].finish_load(res) {
                changed = true;
                // only a change of real folder counts: going into an archive,
                // around in it and out again is not a trip somewhere else
                if self.panels[idx].real_cwd() != before_real {
                    self.prev_dirs[idx] = Some(before_real);
                }
                self.preview_refresh();
                if idx == self.active
                    && kind != Some(LoadKind::Reload)
                    && let Some(err) = self.panels[idx].error.clone()
                {
                    self.status = Some(err);
                }
                if idx == self.active
                    && kind == Some(LoadKind::Enter)
                    && let Some(note) = self.panels[idx].location.archive().and_then(|a| a.notice())
                {
                    self.status = Some(note);
                }
                if idx == self.active
                    && self.panels[idx]
                        .location
                        .session()
                        .is_some_and(|s| !s.is_alive())
                {
                    self.status = Some(disconnected_msg().into());
                }
                if std::mem::take(&mut self.panels[idx].reload_after_load) {
                    self.reload_panel(idx, None);
                }
            }
        }
        // disk space trails its listing (so after it here, even when both
        // came at once); a panel that moved on drops it
        for sp in self.loader.try_spaces() {
            if let Some(p) = self.panels.get_mut(sp.key) {
                changed |= p.set_space(sp.id, &sp.dir, sp.space);
            }
        }
        changed
    }

    /// Poll background loads and the job; returns true when the screen needs a redraw.
    pub fn tick(&mut self) -> bool {
        let loaded = self.drain_loads() | self.tick_connect();
        let task =
            self.tick_task() | self.tick_viewer_load() | self.tick_probe() | self.tick_uploads();
        let spawned = self.tick_spawn()
            | self.tick_place()
            | self.tick_pair()
            | self.tick_tree()
            | self.tick_search()
            | self.tick_compare()
            | self.tick_dircmp()
            | self.props.tick();
        let preview = self.tick_preview() | self.viewer.as_mut().is_some_and(|v| v.tick_md());
        // a question held back by a prompt is asked once the prompt is over;
        // a freed slot (or a dropped connection) is seen to at once
        let asked = self.dialog.is_none() && self.job.is_some() && {
            let before = self.dialog.is_some();
            self.open_pending_conflict();
            self.dialog.is_some() != before
        };
        self.take_resolved();
        self.open_waiting_stranded();
        let before = (self.queue.active(), self.job.is_some(), self.task.is_some());
        self.pump_queue();
        let pumped = before != (self.queue.active(), self.job.is_some(), self.task.is_some());
        self.track_history();
        self.sync_filter();
        // the Classic clock: redraw once the minute it shows has passed
        let minute = self.mode == Mode::Classic
            && self
                .drawn_minute
                .is_some_and(|m| m != crate::clock::unix_secs((self.clock)()).div_euclid(60));
        self.tick_job() || loaded || task || preview || spawned || minute || asked || pumped
    }

    /// Show the newest finished background-spawn result.
    fn tick_spawn(&mut self) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.spawn_rx.try_recv() {
            self.status = Some(msg);
            changed = true;
        }
        changed
    }

    fn tick_task(&mut self) -> bool {
        let Some(task) = self.task.as_ref() else {
            return false;
        };
        let result = match task.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(task) = self.task.take() else {
            return false;
        };
        let queued = self.task_job.take();
        match (task.kind, result) {
            (BgKind::Trash, Some(BgResult::Trash(tracked))) => {
                let TrackedDelete {
                    results,
                    undo,
                    lost,
                } = tracked;
                let failed: Vec<&(PathBuf, Result<(), String>)> =
                    results.iter().filter(|(_, r)| r.is_err()).collect();
                let done: Vec<PathBuf> = results
                    .iter()
                    .filter(|(_, r)| r.is_ok())
                    .map(|(p, _)| p.clone())
                    .collect();
                let ok = done.len();
                let first = failed
                    .first()
                    .and_then(|(_, r)| r.as_ref().err())
                    .cloned()
                    .unwrap_or_default();
                let mut status = match failed.len() {
                    0 => crate::tr!("휴지통: {ok}개", "Trash: {ok} items"),
                    _ if ok == 0 => crate::tr!("오류: {first}", "Error: {first}"),
                    n => crate::tr!(
                        "휴지통: {ok}개, 실패 {n}개: {first}",
                        "Trash: {ok} items, {n} failed: {first}"
                    ),
                };
                if lost > 0 {
                    status.push_str(crate::i18n::t(" · 되돌리기 정보 없음", " · no undo info"));
                }
                if !undo.is_empty() {
                    self.undo.push(UndoOp::Trash { items: undo });
                }
                let state = if failed.is_empty() {
                    tasks::State::Done
                } else {
                    tasks::State::Failed
                };
                if let Some(id) = queued {
                    let held = self.queue.finish(id, state, Some(status.clone()));
                    if state != tasks::State::Done {
                        self.give_back_selection(id, &done);
                    }
                    for h in &held {
                        self.give_back_selection(*h, &[]);
                    }
                    if !held.is_empty() {
                        status.push_str(&held_note(held.len()));
                    }
                }
                self.reload_both();
                self.status = Some(status);
            }
            (
                BgKind::Mkdir {
                    panel,
                    parent,
                    name,
                },
                Some(BgResult::Mkdir(res)),
            ) => match res {
                Ok(path) => {
                    self.undo.push(UndoOp::Mkdir { path });
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("폴더 생성: {name}", "Folder created: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (BgKind::Rename { panel, from, name }, Some(BgResult::Rename(res))) => match res {
                Ok(to) => {
                    let parent = from.parent().map(PathBuf::from).unwrap_or_default();
                    self.undo.push(UndoOp::Rename { from, to });
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("이름 변경: {name}", "Renamed: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (
                BgKind::MultiRename {
                    panel,
                    dir,
                    pairs,
                    focus,
                },
                Some(BgResult::MultiRename(res)),
            ) => match res {
                Ok(()) => {
                    // the selection follows the names
                    let p = &mut self.panels[panel];
                    if p.cwd == dir {
                        // all old names out first: a chain or a swap puts a new
                        // name where an old one was
                        let moved: Vec<&String> = pairs
                            .iter()
                            .filter(|(old, _)| p.selected.remove(std::ffi::OsStr::new(old)))
                            .map(|(_, new)| new)
                            .collect();
                        p.selected.extend(moved.into_iter().map(OsString::from));
                    }
                    let n = pairs.len();
                    self.undo.push(UndoOp::BatchRename {
                        dir: dir.clone(),
                        pairs,
                    });
                    self.after_fs_op(
                        panel,
                        &dir,
                        focus.as_deref(),
                        crate::tr!("이름 변경: {n}개", "Renamed: {n}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    let mut msg = crate::tr!("오류: {}", "Error: {}", e.message);
                    if e.rolled_back {
                        msg.push_str(crate::i18n::t(
                            " · 모두 원래대로 되돌림",
                            " · everything put back",
                        ));
                    }
                    self.status = Some(msg);
                    self.notice_stranded(&e.cause, &e.stranded);
                }
            },
            (
                BgKind::RemoteMkdir {
                    panel,
                    parent,
                    name,
                    session,
                },
                Some(BgResult::RemoteMkdir(res)),
            ) => match res {
                Ok(path) => {
                    self.undo.push(UndoOp::RemoteMkdir { session, path });
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("폴더 생성: {name}", "Folder created: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (
                BgKind::RemoteRename {
                    panel,
                    from,
                    name,
                    session,
                },
                Some(BgResult::RemoteRename(res)),
            ) => match res {
                Ok(to) => {
                    let parent = from.parent().map(PathBuf::from).unwrap_or_default();
                    self.undo.push(UndoOp::RemoteRename { session, from, to });
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("이름 변경: {name}", "Renamed: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (BgKind::RemoteDelete { panel, cwd, paths }, Some(BgResult::RemoteDelete(res))) => {
                // Even a failed rm -rf may have removed some of the items.
                self.clear_selection(panel, &cwd, &paths);
                self.reload_both();
                self.status = Some(match res {
                    Ok(()) => crate::tr!(
                        "영구 삭제: {}개 (원격 삭제는 되돌릴 수 없음)",
                        "Permanently deleted: {} items (remote delete cannot be undone)",
                        paths.len()
                    ),
                    Err(e) => crate::tr!("오류: {e}", "Error: {e}"),
                });
            }
            (
                BgKind::RemoteFetch {
                    panel,
                    session,
                    remote,
                    purpose,
                },
                Some(BgResult::RemoteFetch(res)),
            ) => self.finish_fetch(panel, session, remote, purpose, res),
            (BgKind::RemoteCd { panel, session }, Some(BgResult::RemoteCd(res))) => {
                let same = self.panels[panel]
                    .location
                    .session()
                    .is_some_and(|s| Arc::ptr_eq(s, &session));
                match res {
                    Ok(dir) if same => {
                        self.status = None;
                        self.invalidate_probe();
                        let id = self.next_id();
                        let req =
                            self.panels[panel].begin_change_dir(id, dir, None, LoadKind::Enter);
                        self.dispatch(panel, req);
                    }
                    Ok(_) => self.status = None, // the panel left that host meanwhile
                    Err(e) => self.status = Some(e),
                }
            }
            (BgKind::OpenOsTrash, Some(BgResult::OpenOsTrash(res))) => {
                self.status = Some(match res {
                    Ok(()) => crate::i18n::t(
                        "Finder 휴지통을 열었음 · 복원은 '되돌려 놓기'",
                        "Opened Finder trash · restore with 'Put Back'",
                    )
                    .to_string(),
                    Err(e) => crate::tr!("오류: {e}", "Error: {e}"),
                });
            }
            (BgKind::TrashList { panel }, Some(BgResult::TrashList(res))) => {
                self.status = match self.apply_trash_listing(panel, &res) {
                    Ok(()) => None,
                    Err(e) => Some(crate::tr!("오류: {e}", "Error: {e}")),
                };
            }
            (
                BgKind::TrashRestore { panel },
                Some(BgResult::TrashRestore(result, unknown, list)),
            ) => {
                self.finish_trash_restore(panel, result, unknown, list);
            }
            (BgKind::TrashPurge { panel }, Some(BgResult::TrashPurge(report, list))) => {
                let _ = self.apply_trash_listing_all(panel, &list);
                let skipped = report.skipped;
                self.status = Some(match report.error {
                    Some(e) => crate::tr!("오류: {e}", "Error: {e}"),
                    None if skipped > 0 => crate::tr!(
                        "영구 삭제: {}개, 휴지통 항목이 바뀌어 건너뜀 {skipped}개",
                        "Permanently deleted: {} items, {skipped} skipped (trash changed)",
                        report.purged
                    ),
                    None => crate::tr!(
                        "영구 삭제: {}개",
                        "Permanently deleted: {} items",
                        report.purged
                    ),
                });
            }
            (BgKind::ConfigReload, Some(BgResult::Settings(settings, icons_on))) => {
                self.settings = *settings;
                // a set the new config no longer has falls back to the default
                let sets = self.settings.columns.len();
                for p in &mut self.panels {
                    if p.col_set >= sets {
                        p.col_set = 0;
                    }
                }
                self.apply_theme();
                self.apply_lang();
                self.icons_on = icons_on;
                if self.apply_owner_lookup() {
                    self.reload_both();
                }
                self.status = Some(
                    config::warning_summary(&self.settings.warnings).unwrap_or_else(|| {
                        crate::i18n::t("설정을 다시 읽었음", "Config reloaded").to_string()
                    }),
                );
            }
            (BgKind::ThemeSave { mode, name }, Some(BgResult::ThemeSaved(res))) => {
                self.status = Some(match res {
                    Ok(()) => crate::tr!(
                        "테마 저장: {name} ({})",
                        "Theme saved: {name} ({})",
                        mode.key()
                    ),
                    Err(e) => crate::tr!("테마 저장 실패: {e}", "Theme save failed: {e}"),
                });
            }
            (BgKind::Undo, Some(BgResult::Undo(done))) => {
                if let Some(retry) = done.retry {
                    self.undo.push(retry);
                }
                self.reload_both();
                let msg = match done.message {
                    Ok(m) | Err(m) => m,
                };
                self.status = Some(msg.clone());
                self.notice_stranded(&msg, &done.stranded);
            }
            _ => {
                let mut msg =
                    crate::i18n::t("오류: 작업이 중단됨", "Error: operation aborted").to_string();
                if let Some(id) = queued {
                    // a delete's worker died: some items may be gone, some not
                    msg = crate::i18n::t(
                        "삭제 작업이 중단됨: 일부만 지워졌을 수 있으니 목록을 확인하세요",
                        "The delete stopped unexpectedly: some items may be deleted, check the lists",
                    )
                    .to_string();
                    let held = self
                        .queue
                        .finish(id, tasks::State::Failed, Some(msg.clone()));
                    self.give_back_selection(id, &[]);
                    for h in &held {
                        self.give_back_selection(*h, &[]);
                    }
                    if !held.is_empty() {
                        msg.push_str(&held_note(held.len()));
                    }
                }
                self.reload_both();
                self.status = Some(msg);
            }
        }
        self.pump_queue();
        true
    }

    /// Names left behind by a failed rename batch (or its undo) get a dialog
    /// that cannot be missed; one that is already open is not replaced, so
    /// they go to the status line instead.
    fn notice_stranded(&mut self, cause: &str, stranded: &[(String, String)]) {
        if stranded.is_empty() {
            return;
        }
        if !self.calm() {
            // something else has the keyboard (or a window is open): the
            // names go to the status line now and the notice waits its turn
            let left: Vec<String> = stranded.iter().map(|(n, o)| format!("{n} → {o}")).collect();
            let more = self.status.take().unwrap_or_default();
            self.status = Some(format!("{more} · {}", left.join(", ")));
            self.stranded_waiting
                .push((cause.to_string(), stranded.to_vec()));
            return;
        }
        self.open_stranded(cause, stranded);
    }

    fn open_stranded(&mut self, cause: &str, stranded: &[(String, String)]) {
        self.dialog = Some((
            Dialog::danger(
                crate::i18n::t("이름 변경 실패", "Rename failed"),
                stranded_lines(cause, stranded),
            ),
            PendingAction::Notice,
        ));
    }

    /// Show a rename-failure notice that had to wait.
    fn open_waiting_stranded(&mut self) {
        if self.stranded_waiting.is_empty() || !self.calm() {
            return;
        }
        let (cause, stranded) = self.stranded_waiting.remove(0);
        self.open_stranded(&cause, &stranded);
    }

    /// A remote download finished: edit it, or run the program chosen for it.
    fn finish_fetch(
        &mut self,
        panel: usize,
        session: Arc<RemoteSession>,
        remote: PathBuf,
        purpose: FetchPurpose,
        res: Result<EditCopy, String>,
    ) {
        let copy = match res {
            Ok(c) => c,
            Err(e) => {
                self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                return;
            }
        };
        match purpose {
            FetchPurpose::Edit => self.begin_remote_edit(session, remote, copy, panel),
            FetchPurpose::Rule(rule) => {
                let EditCopy { dir, local, .. } = copy;
                let queued = self.run_rule(&rule, local);
                self.adopt_temp(dir, queued);
            }
            FetchPurpose::System => {
                let EditCopy { dir, local, .. } = copy;
                let queued = self.run_system(local);
                self.adopt_temp(dir, queued);
            }
        }
    }

    /// Tie a downloaded copy's lifetime to the program started on it: a
    /// foreground run removes it afterwards, a background opener keeps it
    /// until the app exits, a failed start removes it right away.
    fn adopt_temp(&mut self, dir: tempfile::TempDir, started: bool) {
        if !started {
            return;
        }
        match self.pending_run.as_mut() {
            Some(job) => job.temp = Some(dir),
            None => self.keep_temp.push(dir),
        }
    }

    fn reload_both(&mut self) {
        for i in 0..2 {
            self.reload_after_op(i, None);
        }
    }

    /// Reload after a finished task/job. A panel that is already navigating
    /// (Enter/Parent) keeps its pending load: it reads the directory fresh anyway
    /// and a reload would supersede the navigation.
    fn reload_after_op(&mut self, idx: usize, focus: Option<OsString>) {
        let navigating = self.panels[idx]
            .loading
            .as_ref()
            .is_some_and(|r| r.kind != LoadKind::Reload);
        if navigating {
            // Reload as soon as the navigation lands so the task's changes show.
            self.panels[idx].reload_after_load = true;
        } else {
            self.reload_panel(idx, focus);
        }
    }

    /// Drop the selection of `paths` in panel `idx`, unless it moved elsewhere.
    fn clear_selection(&mut self, idx: usize, cwd: &std::path::Path, paths: &[PathBuf]) {
        let panel = &mut self.panels[idx];
        if panel.cwd != cwd {
            return;
        }
        for p in paths {
            if let Some(name) = p.file_name() {
                panel.selected.remove(name);
            }
        }
    }

    fn tick_job(&mut self) -> bool {
        let Some(job) = self.job.as_mut() else {
            return false;
        };
        let events = job.handle.try_events();
        if events.is_empty() {
            return false;
        }
        let mut finished = None;
        for ev in &events {
            job.view.apply(ev);
            match ev {
                // asked once the user is not busy with something else
                JobEvent::Conflict { dest } => {
                    self.pending_conflict = Some(dest.clone());
                    self.queue.set_asking(job.id, true);
                }
                JobEvent::Large { bytes } => {
                    self.pending_large = Some(*bytes);
                    self.queue.set_asking(job.id, true);
                }
                JobEvent::Finished { report } => finished = Some(report.clone()),
                _ => {}
            }
        }
        let (id, cancelling) = (job.id, job.cancelling);
        let v = &job.view;
        let progress = tasks::Progress {
            done: v.files_done,
            total: v.files_total,
            percent: v.percent(),
        };
        let line = v.status_line();
        self.queue.set_progress(id, progress);
        match finished {
            Some(report) => self.finish_job(report),
            None => {
                self.open_pending_conflict();
                if !cancelling {
                    self.status = Some(self.with_queue_note(line));
                }
            }
        }
        true
    }

    /// The running job's status line plus how many wait and how many ended
    /// badly.
    fn with_queue_note(&self, line: String) -> String {
        use unicode_width::UnicodeWidthStr;
        let mut note = String::new();
        let waiting = self.queue.waiting();
        if waiting > 0 {
            note.push_str(&crate::tr!(" · 대기 {waiting}", " · {waiting} waiting"));
        }
        let problems = self.queue.problems();
        if problems > 0 {
            note.push_str(&crate::tr!(" · 문제 {problems}", " · {problems} failed"));
        }
        // the counts are what the user must see: a long name gives way
        let room = usize::from(self.term_width)
            .saturating_sub(1)
            .saturating_sub(note.width());
        if room > 0 && self.term_width > 0 && line.width() > room {
            let cut = ui::fit_width(&line, room);
            return format!("{}{note}", cut.trim_end());
        }
        format!("{line}{note}")
    }

    fn finish_job(&mut self, report: OpReport) {
        let Some(job) = self.job.take() else {
            return;
        };
        self.pending_conflict = None;
        self.pending_large = None;
        self.ask_job = None;
        self.ask_open = None;
        // Partial moves are undoable whatever the outcome.
        if job.kind == JobKind::Move
            && (!report.moved.is_empty() || !report.removed_dirs.is_empty())
        {
            self.undo.push(UndoOp::Move {
                pairs: report.moved.clone(),
                removed_dirs: report.removed_dirs.clone(),
            });
        }
        // (the selection of the sources left it when the job was confirmed)
        let mut status = job_summary(job.kind, &report);
        // A conflict dialog may still be open for a job that just ended.
        if matches!(
            self.dialog,
            Some((_, PendingAction::Conflict | PendingAction::ExtractLarge))
        ) {
            self.dialog = None;
        }
        let (paths, exact) = self
            .queue
            .get(job.id)
            .map(|j| (j.meta.paths.clone(), j.meta.exact))
            .unwrap_or_default();
        let end = ending(exact, &paths, &report);
        let held = self.queue.finish_holding(
            job.id,
            end.state,
            Some(status.clone()),
            &end.hold,
            end.undone,
        );
        if end.state != tasks::State::Done {
            self.give_back_selection(job.id, &report.done_sources);
        }
        for h in &held {
            self.give_back_selection(*h, &[]);
        }
        if !held.is_empty() {
            status.push_str(&held_note(held.len()));
        }
        self.reload_both();
        self.status = Some(status);
        self.pump_queue();
    }

    /// The text that names a job in a question: `#3 Copy a.txt → /dst`.
    fn job_line(&self, id: JobId) -> String {
        let Some(j) = self.queue.get(id) else {
            return String::new();
        };
        crate::tr!(
            "작업 #{id}: {} {} → {}",
            "Job #{id}: {} {} → {}",
            j.meta.kind.label(),
            ui::tail_width(&j.meta.from, 24),
            ui::tail_width(&j.meta.to, 30)
        )
    }

    /// Nothing else has the keyboard: no dialog, prompt, command line, page
    /// or menu a question could take keys from.
    fn calm(&self) -> bool {
        self.dialog.is_none()
            && self.cmdline.is_none()
            && self.filter_input.is_none()
            && self.tree.is_none()
            && self.screen.is_none()
            && self.viewer.is_none()
            && self.search.is_none()
            && self.compare.is_none()
            && self.dircmp.is_none()
            && self.rename.is_none()
            && self.menu.is_none()
            && self.job_list.is_none()
            && self.props.open.is_none()
    }

    /// Ask a job's question once nothing else has the keyboard. Until then
    /// the worker waits (it can still be cancelled) and the UI goes on.
    fn open_pending_conflict(&mut self) {
        if !self.calm() {
            return;
        }
        let Some(id) = self.job.as_ref().map(|j| j.id) else {
            return;
        };
        // a question never takes over a plain panel by itself: it opens when
        // the user asks for it, or at once for the job just confirmed
        let wanted = self.ask_wanted == Some(id);
        if !wanted && self.ask_fresh != Some(id) {
            return;
        }
        if (self.pending_conflict.is_some() || self.pending_large.is_some()) && !wanted {
            // keys already on their way must not answer it; the question
            // that follows an answer gets only a very short guard
            let soon = self.ask_answered.is_some_and(|(j, at)| {
                j == id && (self.mono)().saturating_duration_since(at) < Duration::from_secs(1)
            });
            let guard = if soon {
                self.ask_guard / 4
            } else {
                self.ask_guard
            };
            self.ask_guard_len = guard;
            self.ask_ignore_until = (!guard.is_zero()).then(|| (self.mono)() + guard);
        } else {
            // asked for: no guard, but typing signs start one of full length
            self.ask_guard_len = self.ask_guard;
            self.ask_ignore_until = None;
        }
        if wanted {
            // asked for: the job's next questions follow at once, as long as
            // no other key is pressed
            self.ask_fresh = Some(id);
        }
        self.ask_wanted = None;
        if let Some(dest) = self.pending_conflict.take() {
            let line = self.job_line(id);
            self.ask_job = Some(id);
            self.dialog = Some((conflict_dialog(&dest, &line), PendingAction::Conflict));
            self.ask_open = Some(Asked::Conflict(dest));
        } else if let Some(bytes) = self.pending_large.take() {
            let line = self.job_line(id);
            self.ask_job = Some(id);
            self.dialog = Some(Self::large_dialog(bytes, &line));
            self.ask_open = Some(Asked::Large(bytes));
        }
    }

    /// The running job gets the answer to the question on screen, and only
    /// when the question is its own.
    fn answer_job(&mut self, answer: ConflictAnswer) {
        let Some(job) = self.job.as_ref() else {
            return;
        };
        if self.ask_job != Some(job.id) {
            return;
        }
        job.handle.answer(answer);
        let id = job.id;
        self.ask_open = None;
        self.ask_answered = Some((id, (self.mono)()));
        self.queue.set_asking(id, false);
    }

    fn open_mkdir(&mut self) {
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("새 폴더", "New folder"),
                crate::i18n::t("폴더 이름:", "Folder name:"),
                "",
            ),
            PendingAction::Mkdir { at },
        ));
    }

    fn open_rename(&mut self) {
        let panel = self.active_panel();
        let Some(e) = panel.current().filter(|e| e.kind != EntryKind::Parent) else {
            return;
        };
        let from = panel.cwd.join(&e.os_name);
        let name = e.os_name.to_string_lossy().into_owned();
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("이름 변경", "Rename"),
                crate::i18n::t("새 이름:", "New name:"),
                &name,
            ),
            PendingAction::Rename { from, at },
        ));
    }

    fn open_trash(&mut self) {
        let names = self.selected_or_current();
        if names.is_empty() {
            return;
        }
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            // No trash on a remote host: a red permanent-delete confirmation.
            let mut msg: Vec<String> = names
                .iter()
                .take(5)
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            if names.len() > 5 {
                msg.push(crate::tr!("외 {}개", "and {} more", names.len() - 5));
            }
            let title = crate::tr!(
                "영구 삭제 (원격: {})",
                "Permanent delete (remote: {})",
                session.name
            );
            self.status = None;
            self.dialog = Some((
                Dialog::danger(&title, msg),
                PendingAction::RemoteDelete {
                    panel: self.active,
                    session,
                    cwd,
                    names,
                },
            ));
            return;
        }
        let paths: Vec<PathBuf> = names.iter().map(|n| cwd.join(n)).collect();
        let mut msg: Vec<String> = names
            .iter()
            .take(5)
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        if names.len() > 5 {
            msg.push(crate::tr!("외 {}개", "and {} more", names.len() - 5));
        }
        self.status = None;
        self.dialog = Some((
            Dialog::confirm(crate::i18n::t("휴지통으로 이동", "Move to trash"), msg),
            PendingAction::Trash { paths },
        ));
    }

    // ---- trash view ----

    /// Make panel `i` (0 left, 1 right) the active one, as Tab would.
    fn focus_panel(&mut self, i: usize) {
        if self.active != i {
            self.invalidate_probe();
            self.active = i;
        }
    }

    fn open_trash_view(&mut self) {
        if self.task.is_some() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        if !self.trash.supports_view() {
            // No in-panel view: the OS file manager shows (and restores from)
            // the trash. Spawning a process must not block the UI.
            let store = Arc::clone(&self.trash);
            self.task = Some(BgTask::spawn(BgKind::OpenOsTrash, move || {
                BgResult::OpenOsTrash(store.open_os_trash())
            }));
            self.status = Some(crate::i18n::t("휴지통 여는 중…", "Opening trash…").into());
            return;
        }
        let idx = self.active;
        self.trash_views[idx] = Some(TrashView::new(self.panels[idx].cwd.clone()));
        let store = Arc::clone(&self.trash);
        self.task = Some(BgTask::spawn(BgKind::TrashList { panel: idx }, move || {
            BgResult::TrashList(store.list())
        }));
        self.status = Some(crate::i18n::t("휴지통 읽는 중…", "Reading trash…").into());
    }

    fn close_trash_view(&mut self, idx: usize) {
        if self.trash_views[idx].take().is_some() {
            self.status = None;
            // Restores may have changed the directory underneath.
            self.reload_after_op(idx, None);
        }
    }

    fn handle_trash_key(&mut self, key: KeyEvent) {
        let idx = self.active;
        let page = self.page_height.max(1);
        let moved = |app: &mut App, f: &dyn Fn(&mut TrashView)| {
            if app.task.is_none() {
                app.status = None;
            }
            if let Some(v) = app.trash_views[idx].as_mut() {
                f(v);
            }
        };
        let Some(action) = self.settings.keymap.lookup(Context::Trash, &key) else {
            if matches!(key.code, KeyCode::F(_)) {
                self.status = Some(
                    crate::i18n::t("휴지통에서는 사용할 수 없음", "Not available in trash").into(),
                );
            }
            return;
        };
        match action {
            Action::Cancel | Action::Parent => self.close_trash_view(idx),
            Action::SwitchPanel => self.active = 1 - self.active,
            Action::FocusLeft => self.focus_panel(0),
            Action::FocusRight => self.focus_panel(1),
            Action::Quit | Action::QuitNoCd => self.quit(action == Action::Quit),
            // Already in the trash view.
            Action::TrashView => {}
            Action::JobList => self.open_job_list(),
            Action::QuickView => self.toggle_quick_view(),
            Action::Delete => self.open_trash_purge(),
            Action::Copy | Action::Enter => self.open_trash_restore(),
            Action::CursorUp => moved(self, &TrashView::move_up),
            Action::CursorDown => moved(self, &TrashView::move_down),
            Action::PageUp => moved(self, &|v| v.page_up(page)),
            Action::PageDown => moved(self, &|v| v.page_down(page)),
            Action::Home => moved(self, &TrashView::home),
            Action::End => moved(self, &TrashView::end),
            Action::ToggleSelect => moved(self, &TrashView::toggle_current),
            _ => {
                if matches!(key.code, KeyCode::F(_)) {
                    self.status = Some(
                        crate::i18n::t("휴지통에서는 사용할 수 없음", "Not available in trash")
                            .into(),
                    );
                }
            }
        }
    }

    /// Entries a restore/purge in panel `idx` applies to.
    fn trash_targets(&self, idx: usize) -> Vec<TrashEntry> {
        self.trash_views[idx]
            .as_ref()
            .map(TrashView::targets)
            .unwrap_or_default()
    }

    fn open_trash_restore(&mut self) {
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let idx = self.active;
        let entries = self.trash_targets(idx);
        if entries.is_empty() {
            return;
        }
        // Items without a known original location cannot be restored.
        let (known, unknown): (Vec<TrashEntry>, Vec<TrashEntry>) = entries
            .into_iter()
            .partition(|e| e.original_path().is_some());
        if known.is_empty() {
            let names: Vec<String> = unknown.iter().take(3).map(TrashEntry::name).collect();
            self.status = Some(crate::tr!(
                "원래 위치를 알 수 없어 복원할 수 없음: {}",
                "Cannot restore, original location unknown: {}",
                names.join(", ")
            ));
            return;
        }
        let skipped = unknown.len();
        let store = Arc::clone(&self.trash);
        self.task = Some(BgTask::spawn(
            BgKind::TrashRestore { panel: idx },
            move || {
                let result = trash::restore_verified(&*store, &known);
                BgResult::TrashRestore(result, skipped, store.list())
            },
        ));
        self.status = Some(crate::i18n::t("복원 중…", "Restoring…").into());
    }

    fn open_trash_purge(&mut self) {
        let idx = self.active;
        let entries = self.trash_targets(idx);
        if entries.is_empty() {
            return;
        }
        let mut msg: Vec<String> = entries.iter().take(5).map(TrashEntry::name).collect();
        if entries.len() > 5 {
            msg.push(crate::tr!("외 {}개", "and {} more", entries.len() - 5));
        }
        self.status = None;
        self.dialog = Some((
            Dialog::danger(crate::i18n::t("영구 삭제", "Permanent delete"), msg),
            PendingAction::TrashPurge {
                panel: idx,
                entries,
            },
        ));
    }

    /// Apply a fresh listing to the trash view of `panel` (if still open);
    /// returns the error message on failure.
    fn apply_trash_listing(&mut self, panel: usize, res: &TrashListing) -> Result<(), String> {
        let Some(view) = self.trash_views[panel].as_mut() else {
            return Ok(());
        };
        match res {
            Ok(entries) => {
                view.set_entries(entries.clone());
                Ok(())
            }
            Err(e) => {
                view.loading = false;
                view.error = Some(e.clone());
                Err(e.clone())
            }
        }
    }

    /// Apply one listing to every open trash view (a change in one panel
    /// affects the other); returns `panel`'s error.
    fn apply_trash_listing_all(&mut self, panel: usize, res: &TrashListing) -> Result<(), String> {
        let _ = self.apply_trash_listing(1 - panel, res);
        self.apply_trash_listing(panel, res)
    }

    fn finish_trash_restore(
        &mut self,
        panel: usize,
        result: RestoreResult,
        unknown: usize,
        list: TrashListing,
    ) {
        let _ = self.apply_trash_listing_all(panel, &list);
        let dirs: Vec<PathBuf> = result
            .restored
            .iter()
            .filter_map(|p| p.parent().map(PathBuf::from))
            .collect();
        for i in 0..2 {
            if dirs.contains(&self.panels[i].cwd) {
                self.reload_after_op(i, None);
            }
        }
        let mut status = result.summary();
        if unknown > 0 {
            status.push_str(&crate::tr!(
                " · 원래 위치를 알 수 없어 건너뜀: {unknown}개",
                " · skipped, original location unknown: {unknown}"
            ));
        }
        self.status = Some(status);
    }

    fn handle_dialog_key(&mut self, key: KeyEvent) {
        if matches!(
            self.dialog,
            Some((_, PendingAction::Conflict | PendingAction::ExtractLarge))
        ) {
            match self.question_key(&key) {
                QuestionKey::Swallow => return,
                QuestionKey::Elsewhere => {
                    // not for the question: it waits, and the key does what
                    // it does on whatever is underneath
                    self.question_back_to_waiting();
                    self.handle_key_inner(key);
                    return;
                }
                QuestionKey::Dialog => {}
            }
        }
        self.dispatch_dialog_key(key);
        self.open_pending_conflict();
    }

    /// What a key does to the job question on screen.
    ///
    /// Only the keys the question has use for count: Esc, Enter, Tab and the
    /// arrows, and plain letters. Anything else (Ctrl/Alt chords, F-keys,
    /// Backspace, ...) is no answer and no part of answering: it sends the
    /// question back to waiting. The guard slides: every key it swallows
    /// restarts it, so typing (even into a window the key opened) never gets
    /// to answer. After the guard a plain letter that is not an answer is
    /// taken for typing as well and restarts it, so "foo" cannot end in the
    /// `o` of Overwrite; a letter that is an answer, after a pause, answers.
    fn question_key(&mut self, key: &KeyEvent) -> QuestionKey {
        let now = (self.mono)();
        let mapped = self.dialog_key(*key);
        let chord = mapped
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let for_question = !chord
            && matches!(
                mapped.code,
                KeyCode::Esc
                    | KeyCode::Enter
                    | KeyCode::Tab
                    | KeyCode::BackTab
                    | KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Char(_)
            );
        if !for_question {
            return QuestionKey::Elsewhere;
        }
        let guarded = self.ask_ignore_until.is_some_and(|u| now < u);
        let answer_letter = matches!(mapped.code, KeyCode::Char(_))
            && self.dialog.as_mut().is_some_and(|(d, _)| {
                // a trial on a copy: does this letter pick an option?
                !matches!(d.clone().handle_key(mapped), DialogResult::Pending)
            });
        let typing = matches!(mapped.code, KeyCode::Char(_)) && !answer_letter;
        if guarded || typing {
            let len = if self.ask_guard_len.is_zero() {
                self.ask_guard
            } else {
                self.ask_guard_len
            };
            self.ask_ignore_until = (!len.is_zero()).then(|| now + len);
            return QuestionKey::Swallow;
        }
        self.ask_ignore_until = None;
        QuestionKey::Dialog
    }

    /// Take the job question off the screen without answering it: the job
    /// stays blocked (and can be cancelled), the question is listed as
    /// waiting and opens again from the job list.
    fn question_back_to_waiting(&mut self) {
        if let Some(asked) = self.ask_open.take() {
            match asked {
                Asked::Conflict(dest) => self.pending_conflict = Some(dest),
                Asked::Large(bytes) => self.pending_large = Some(bytes),
            }
        }
        self.dialog = None;
        self.ask_job = None;
        self.ask_fresh = None;
        self.ask_wanted = None;
        self.ask_ignore_until = None;
    }

    /// Map a key through the dialog context: bound confirm/cancel keys become
    /// Enter/Esc. In text inputs, plain characters are always text.
    fn dialog_key(&self, key: KeyEvent) -> KeyEvent {
        let Some((dlg, _)) = self.dialog.as_ref() else {
            return key;
        };
        let plain_char = matches!(key.code, KeyCode::Char(_))
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if matches!(dlg, Dialog::Input { .. }) && plain_char {
            return key;
        }
        let code = match self.settings.keymap.lookup(Context::Dialog, &key) {
            Some(Action::Confirm) => KeyCode::Enter,
            Some(Action::Cancel) => KeyCode::Esc,
            _ => return key,
        };
        KeyEvent::new_with_kind(code, KeyModifiers::NONE, key.kind)
    }

    fn dispatch_dialog_key(&mut self, key: KeyEvent) {
        let key = self.dialog_key(key);
        let Some((dlg, _)) = self.dialog.as_mut() else {
            return;
        };
        let result = dlg.handle_key(key);
        if result == DialogResult::Pending {
            return;
        }
        let Some((_, action)) = self.dialog.take() else {
            return;
        };
        match (action, result) {
            (PendingAction::Mkdir { at }, DialogResult::Submitted(_))
            | (PendingAction::Rename { at, .. }, DialogResult::Submitted(_))
            | (PendingAction::Transfer { at, .. }, DialogResult::Submitted(_))
                if at != self.panels_at() =>
            {
                self.status = Some(panels_changed_msg().into());
            }
            (PendingAction::FindName, DialogResult::Submitted(pattern)) => {
                let pattern = if pattern.trim().is_empty() {
                    "*".to_string()
                } else {
                    pattern
                };
                self.dialog = Some((
                    Dialog::input_optional(
                        crate::i18n::t("파일 찾기", "Find files"),
                        crate::i18n::t(
                            "찾을 글자 (비우면 이름만 찾음):",
                            "Text to find in files (empty = names only):",
                        ),
                        "",
                    ),
                    PendingAction::FindText { pattern },
                ));
            }
            (PendingAction::FindText { pattern }, DialogResult::Submitted(text)) => {
                self.start_search(pattern, text);
            }
            (PendingAction::SelectPattern { select }, DialogResult::Submitted(text)) => {
                let now = (self.clock)();
                match self.active_panel_mut().select_matching(&text, select, now) {
                    Ok(_) => self.selection_status(),
                    Err(msg) => {
                        // back to the input with the text, to fix it
                        self.show_select_pattern(select, &text);
                        self.status = Some(msg);
                    }
                }
            }
            (PendingAction::Mkdir { .. }, DialogResult::Submitted(name)) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let parent = self.active_panel().cwd.clone();
                let (p, n) = (parent.clone(), name.clone());
                if let Some(session) = self.active_panel().location.session().cloned() {
                    let sess = Arc::clone(&session);
                    self.task = Some(BgTask::spawn(
                        BgKind::RemoteMkdir {
                            panel: self.active,
                            parent,
                            name,
                            session,
                        },
                        move || BgResult::RemoteMkdir(remote_ops::mkdir(&sess, &p, &n)),
                    ));
                    self.status = Some(crate::i18n::t("폴더 생성 중…", "Creating folder…").into());
                    return;
                }
                self.task = Some(BgTask::spawn(
                    BgKind::Mkdir {
                        panel: self.active,
                        parent,
                        name,
                    },
                    move || BgResult::Mkdir(fs_ops::make_dir(&p, &n)),
                ));
                self.status = Some(crate::i18n::t("폴더 생성 중…", "Creating folder…").into());
            }
            (PendingAction::Rename { from, .. }, DialogResult::Submitted(name)) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let (f, n) = (from.clone(), name.clone());
                if let Some(session) = self.active_panel().location.session().cloned() {
                    let sess = Arc::clone(&session);
                    self.task = Some(BgTask::spawn(
                        BgKind::RemoteRename {
                            panel: self.active,
                            from,
                            name,
                            session,
                        },
                        move || BgResult::RemoteRename(remote_ops::rename(&sess, &f, &n)),
                    ));
                    self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
                    return;
                }
                self.task = Some(BgTask::spawn(
                    BgKind::Rename {
                        panel: self.active,
                        from,
                        name,
                    },
                    move || BgResult::Rename(fs_ops::rename(&f, &n)),
                ));
                self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
            }
            (PendingAction::Trash { paths }, DialogResult::Confirmed) => {
                if let Some(msg) = self.earlier_problem(&paths, None) {
                    self.dialog = Some((
                        Self::ask_again_dialog(msg),
                        PendingAction::TrashAfterProblem { paths },
                    ));
                } else {
                    self.queue_trash(paths, false);
                }
            }
            (PendingAction::TrashAfterProblem { paths }, DialogResult::Chosen(1)) => {
                self.queue_trash(paths, true);
            }
            (
                PendingAction::RemoteDelete {
                    panel,
                    session,
                    cwd,
                    names,
                },
                DialogResult::Confirmed,
            ) => {
                let paths: Vec<PathBuf> = names.iter().map(|n| cwd.join(n)).collect();
                if let Some(msg) = self.earlier_problem(&paths, Some(&session.name)) {
                    self.dialog = Some((
                        Self::ask_again_dialog(msg),
                        PendingAction::RemoteDeleteAfterProblem {
                            panel,
                            session,
                            cwd,
                            names,
                        },
                    ));
                } else {
                    self.run_remote_delete(panel, session, cwd, names);
                }
            }
            (
                PendingAction::RemoteDeleteAfterProblem {
                    panel,
                    session,
                    cwd,
                    names,
                },
                DialogResult::Chosen(1),
            ) => self.run_remote_delete(panel, session, cwd, names),
            (PendingAction::TrashPurge { panel, entries }, DialogResult::Confirmed) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let store = Arc::clone(&self.trash);
                self.task = Some(BgTask::spawn(BgKind::TrashPurge { panel }, move || {
                    BgResult::TrashPurge(purge_verified(&*store, &entries), store.list())
                }));
                self.status = Some(crate::i18n::t("영구 삭제 중…", "Deleting permanently…").into());
            }
            (
                PendingAction::DirApply {
                    left,
                    right,
                    batches,
                },
                DialogResult::Confirmed,
            ) => self.start_dircmp_copy(left, right, batches),
            (PendingAction::Transfer { kind, sources, .. }, DialogResult::Submitted(input)) => {
                self.start_job(kind, sources, &input);
            }
            (PendingAction::ExtractLarge, result) => {
                self.answer_job(if result == DialogResult::Chosen(0) {
                    ConflictAnswer::Overwrite
                } else {
                    ConflictAnswer::Cancel
                });
            }
            (PendingAction::FavoriteAdd { path, .. }, DialogResult::Submitted(label)) => {
                if self.add_favorite_path(&path, Some(&label)) {
                    // back to the list, on the new entry
                    let said = self.status.take();
                    let row = self
                        .favorites
                        .entries()
                        .iter()
                        .position(|e| e.path() == Some(path.as_path()))
                        .map_or(0, |i| i + 1);
                    self.open_favorites(row);
                    self.status = said;
                }
            }
            (
                PendingAction::FavoritePairAdd { left, right, row },
                DialogResult::Submitted(label),
            ) => {
                if self.add_favorite_pair_paths(&left, &right, Some(&label)) {
                    let said = self.status.take();
                    let row = self
                        .favorites
                        .entries()
                        .iter()
                        .position(|e| e.pair_paths() == Some((left.as_path(), right.as_path())))
                        .map_or(0, |i| i + 1);
                    self.open_favorites(row);
                    self.status = said;
                } else {
                    // already there (added meanwhile): back to the list
                    let said = self.status.take();
                    self.open_favorites(row);
                    self.status = said;
                }
            }
            (
                PendingAction::FavoriteAdd { row, .. }
                | PendingAction::FavoritePairAdd { row, .. }
                | PendingAction::FavoriteLabel { row, .. },
                DialogResult::Cancelled,
            ) => self.open_favorites(row),
            (PendingAction::FavoriteLabel { target, .. }, DialogResult::Submitted(label)) => {
                let at = self.favorites.position_of(&target);
                match at {
                    Some(i) if self.favorites.set_label(i, Some(&label)) => {
                        self.open_favorites(i + 1);
                        self.save_favorites();
                    }
                    _ => {}
                }
            }
            (PendingAction::QuitJobs { cd }, DialogResult::Confirmed) => {
                self.quit_dropping_jobs(cd);
            }
            (PendingAction::Conflict, result) => {
                let answer = match result {
                    DialogResult::Chosen(0) => ConflictAnswer::Overwrite,
                    DialogResult::Chosen(1) => ConflictAnswer::Skip,
                    DialogResult::Chosen(2) => ConflictAnswer::OverwriteAll,
                    DialogResult::Chosen(3) => ConflictAnswer::SkipAll,
                    _ => ConflictAnswer::Cancel,
                };
                self.answer_job(answer);
            }
            _ => {}
        }
    }

    /// Ctrl+Z: pop the latest op here, reverse it on a worker; the result is
    /// applied (status, retry, reload) from [`App::tick`].
    fn undo(&mut self) {
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let Some(op) = self.undo.pop() else {
            self.status = Some(crate::i18n::t("되돌릴 작업 없음", "Nothing to undo").into());
            return;
        };
        let runner = Arc::clone(&self.undo_runner);
        self.task = Some(BgTask::spawn(BgKind::Undo, move || {
            BgResult::Undo(runner(op))
        }));
        self.status = Some(crate::i18n::t("되돌리는 중…", "Undoing…").into());
    }

    /// Reload panel `idx` (cursor on `focus` if given) and the other panel when
    /// it shows the same directory `dir`, then set the status.
    fn after_fs_op(
        &mut self,
        idx: usize,
        dir: &std::path::Path,
        focus: Option<&str>,
        status: String,
    ) {
        let same_source = self.panels[idx].location.vfs().source_key()
            == self.panels[1 - idx].location.vfs().source_key();
        if same_source && self.panels[1 - idx].cwd == dir {
            self.reload_after_op(1 - idx, None);
        }
        self.reload_after_op(idx, focus.map(OsString::from));
        self.status = Some(status);
    }

    /// Run a navigation action on the active panel, clearing stale status and
    /// surfacing any panel error afterwards.
    fn navigate(&mut self, f: impl FnOnce(&mut Panel)) {
        if self.task.is_none() {
            self.status = None;
        }
        f(self.active_panel_mut());
        self.show_panel_error();
    }

    fn show_panel_error(&mut self) {
        if let Some(err) = self.active_panel().error.clone() {
            self.status = Some(err);
        }
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        self.term_width = frame.area().width;
        let now_secs = crate::clock::unix_secs((self.clock)());
        self.drawn_minute = Some(now_secs.div_euclid(60));
        let rows = panel_rows(self.mode, frame.area().height);
        self.page_height = rows.max(1);
        for p in &mut self.panels {
            p.ensure_visible(rows);
        }
        for v in self.trash_views.iter_mut().flatten() {
            v.ensure_visible(rows);
        }
        let bar_ctx = if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        };
        let fkeys = ui::fkey_bar(&self.settings.keymap, bar_ctx);
        let quick = self.quick_live();
        let trash_note = Preview::Info(
            crate::i18n::t(
                "휴지통에서는 미리보기가 없음",
                "No preview in the trash view",
            )
            .into(),
        );
        let in_trash = self.trash_views[self.active].is_some();
        // Quick View says so; Dev keeps what it had instead of flickering.
        let loading = quick && self.active_panel().loading.is_some();
        let preview_view = self.preview_enabled().then(|| {
            // Nothing to name while the answer is a note or "loading".
            let now = in_trash || loading;
            let title = self
                .preview
                .wanted
                .as_ref()
                .filter(|_| !now)
                .and_then(|t| t.path.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let body = if in_trash {
                PreviewBody::Ready(&trash_note)
            } else if loading {
                PreviewBody::Loading
            } else {
                match (&self.preview.wanted, self.preview.shown_for_wanted()) {
                    (None, _) => PreviewBody::Idle,
                    (Some(_), Some(p)) => PreviewBody::Ready(p),
                    (Some(_), None) => PreviewBody::Loading,
                }
            };
            PreviewView { title, body }
        });
        let notice = self.ask_notice();
        let status_text = self.status_with_notice(self.status.as_deref());
        let themes = [self.panel_theme(0), self.panel_theme(1)];
        let view = View {
            panels: [&self.panels[0], &self.panels[1]],
            active: self.active,
            status: status_text.as_deref(),
            shell: &self.shell,
            assoc: &self.settings.assoc,
            os: std::env::consts::OS,
            mode: self.mode,
            preview: preview_view,
            quick,
            trash: [self.trash_views[0].as_ref(), self.trash_views[1].as_ref()],
            theme: &themes[self.active],
            panel_themes: [&themes[0], &themes[1]],
            fkeys: &fkeys,
            cmdline: self
                .cmdline
                .as_ref()
                .map(|c| (c.value.as_str(), c.cursor, None))
                .or_else(|| {
                    self.filter_input.as_ref().map(|f| {
                        (
                            f.value.as_str(),
                            f.cursor,
                            Some(crate::i18n::t("필터", "Filter")),
                        )
                    })
                }),
            now: crate::clock::local(now_secs),
            icons: self.icons_on,
            columns: [
                self.settings.columns.get(self.panels[0].col_set),
                self.settings.columns.get(self.panels[1].col_set),
            ],
        };
        let viewer_hint = crate::tr!(
            "{} · /: 검색 · n: 다음",
            "{} · /: search · n: next",
            self.close_hint()
        );
        let viewer_hint = match &notice {
            Some(n) => format!("{n} · {viewer_hint}"),
            None => viewer_hint,
        };
        if let Some(tree) = self.tree.as_mut() {
            let walking = self.tree_walk.as_ref().map(|w| w.folders);
            let mode = match (tree.search_active(), walking) {
                (true, _) => crate::tree::HintMode::Search(tree.search_scope()),
                (false, Some(n)) => crate::tree::HintMode::Walking(n),
                (false, None) => crate::tree::HintMode::Idle,
            };
            let hint = crate::tree::hint(&self.settings.keymap, mode);
            let mut footer = crate::tree::Footer {
                note: notice.clone().or_else(|| self.tree_note.clone()),
                search: None,
            };
            if tree.search_active() {
                let scope = tree.search_scope();
                let (pos, total) = tree.search_status();
                let find = crate::tree::FindProgress {
                    searching: self.find_due.is_some()
                        || self.tree_find.as_ref().is_some_and(|f| !f.done),
                    scanned: self.tree_find.as_ref().map_or(0, |f| f.scanned),
                    skipped: self.tree_find.as_ref().map_or(0, |f| f.errors),
                    failed: self.tree_find.as_ref().is_some_and(|f| f.failed),
                };
                let mut count = crate::tree::search_count(
                    scope,
                    tree.search_query().is_empty(),
                    pos,
                    total,
                    find,
                );
                if let Some(n) = walking {
                    let progress = crate::tr!("펼치는 중 {n}개", "expanding {n}");
                    count = format!("{count} · {progress}");
                }
                let queried = !tree.search_query().is_empty();
                if self.tree_find.as_ref().is_some_and(|f| f.capped) {
                    let cap = self.tree_find_cap;
                    footer.note = Some(crate::tr!(
                        "앞의 {cap}개만 보여 줌 (한도)",
                        "Showing the first {cap} matches (limit)"
                    ));
                } else if find.failed {
                    footer.note = Some(
                        crate::i18n::t(
                            "검색이 도중에 멈춤 (결과가 모자랄 수 있음)",
                            "The search ended unexpectedly (results may be missing)",
                        )
                        .to_string(),
                    );
                } else if scope == crate::tree::Scope::Opened && queried && total == 0 {
                    footer.note = Some(crate::tree::no_match_note(&self.settings.keymap));
                } else if scope == crate::tree::Scope::All
                    && queried
                    && total == 0
                    && !find.searching
                    && self.tree_find.is_some()
                {
                    footer.note =
                        Some(crate::i18n::t("일치하는 폴더 없음", "No folder matches").to_string());
                }
                footer.search = Some(crate::tree::SearchLine {
                    query: tree.search_query().to_string(),
                    caret: tree.search_caret(),
                    count,
                });
            }
            crate::tree::render(frame, tree, &self.theme, &hint, self.icons_on, &footer);
        } else if let Some(scr) = self.screen.as_mut() {
            screen::render(frame, scr, &self.theme);
        } else if let Some(v) = self.viewer.as_mut() {
            let hint = &viewer_hint;
            viewer::render(frame, v, &self.theme, hint);
        } else if let Some(sv) = self.search.as_mut() {
            let hint = crate::i18n::t(
                "Enter 이동 · F3 보기 · F4 편집 · Esc 중단/닫기",
                "Enter go · F3 view · F4 edit · Esc stop/close",
            );
            // a message set here (an editor that cannot start) shows too
            let hint = match status_text.as_ref() {
                Some(msg) => format!("{} · {hint}", crate::search_view::clean(msg)),
                None => hint.to_string(),
            };
            crate::search_view::render(frame, sv, &self.theme, &hint);
        } else if let Some(cv) = self.compare.as_mut() {
            let hint = crate::i18n::t(
                "↑↓ 스크롤 · n/p 다음·이전 차이 · e 같은 줄 숨김 · Esc 닫기",
                "↑↓ scroll · n/p next·prev diff · e hide equal · Esc close",
            );
            crate::compare_view::render(frame, cv, &self.theme, hint);
        } else if let Some(dv) = self.dircmp.as_mut() {
            let hint = crate::i18n::t(
                "F5/Enter 복사(삭제 안 함) · Esc 닫기 · ←→ 방향 · Space 건너뜀 · = 지움",
                "F5/Enter copy (no deletes) · Esc close · ←→ way · Space skip · = clear",
            );
            // a message set here (a direction that cannot be) shows too
            let hint = match status_text.as_ref() {
                Some(msg) => format!("{} · {hint}", crate::search_view::clean(msg)),
                None => hint.to_string(),
            };
            crate::dircmp_view::render(frame, dv, &self.theme, &hint);
        } else if let Some(form) = self.rename.as_mut() {
            crate::rename_view::render(frame, form, &self.theme);
        } else {
            ui::draw(frame, &view);
        }
        if let Some(open) = &self.menu {
            menu::render(frame, frame.area(), &open.menu, &self.theme);
        }
        if self.job_list.is_some() {
            let cur = self.list_row();
            // what the popup has room for was seen
            let room = usize::from(frame.area().height.saturating_sub(4)).max(cur + 1);
            self.queue.mark_seen(room);
            menu::render(
                frame,
                frame.area(),
                &tasks::list_menu(&self.queue, cur),
                &self.theme,
            );
        }
        if let Some(p) = self.props.open.as_mut() {
            crate::props_view::render(frame, p, &self.theme);
        }
        if let Some((dlg, _)) = &self.dialog {
            dialog::render_themed(frame, frame.area(), dlg, &self.theme);
        }
    }
}

/// Purge only the `wanted` items that a fresh listing still contains (matched
/// by id); the rest are skipped, never purged.
fn purge_verified(store: &dyn TrashBackend, wanted: &[TrashEntry]) -> PurgeReport {
    let fresh = match store.list() {
        Ok(f) => f,
        Err(e) => {
            return PurgeReport {
                error: Some(e),
                ..Default::default()
            };
        }
    };
    let (keep, skipped) = trash::match_fresh(wanted, &fresh);
    if keep.is_empty() {
        return PurgeReport {
            skipped,
            ..Default::default()
        };
    }
    match store.purge(&keep) {
        Ok(()) => PurgeReport {
            purged: keep.len(),
            skipped,
            error: None,
        },
        Err(e) => PurgeReport {
            skipped,
            error: Some(e),
            ..Default::default()
        },
    }
}

/// The status when the line is full.
fn line_full() -> String {
    crate::i18n::t(
        "작업 대기열이 가득 참 (Alt+J로 목록 확인)",
        "The job line is full (Alt+J lists the jobs)",
    )
    .into()
}

/// What is added to a job's end when the deletes and moves waiting behind it
/// were held.
fn held_note(n: usize) -> String {
    crate::tr!(
        " · 기다리던 작업 {n}개는 앞 작업이 끝나지 않아 실행하지 않음",
        " · {n} waiting jobs not run: the job before them did not finish"
    )
}

/// Status-bar text for a finished copy/move job.
fn job_summary(kind: JobKind, report: &OpReport) -> String {
    let n = report.copied;
    let mut status = match &report.outcome {
        OpOutcome::Done => {
            let mut s = match kind {
                JobKind::Copy => crate::tr!("복사 완료: {n}개", "Copied {n} items"),
                JobKind::Move => crate::tr!("이동 완료: {n}개", "Moved {n} items"),
            };
            if report.skipped > 0 {
                s.push_str(&crate::tr!(", 건너뜀 {}개", ", {} skipped", report.skipped));
            }
            if report.partial > 0 {
                s.push_str(&crate::tr!(
                    ", 일부만 이동 {}개 (원본 유지)",
                    ", {} partially moved (source kept)",
                    report.partial
                ));
            }
            s
        }
        OpOutcome::Cancelled => crate::tr!("취소됨 (처리 {n}개)", "Cancelled ({n} done)"),
        OpOutcome::Failed(msg) if msg.is_empty() => {
            crate::tr!("오류 (처리 {n}개)", "Error ({n} done)")
        }
        OpOutcome::Failed(msg) => crate::tr!("오류: {msg} (처리 {n}개)", "Error: {msg} ({n} done)"),
    };
    if report.changed > 0 {
        status.push_str(&crate::tr!(
            " · 비교 뒤 바뀜 {}개 건너뜀",
            " · {} changed since the compare, skipped",
            report.changed
        ));
    }
    if let Some(first) = report.warnings.first() {
        let shown: String = first.chars().take(60).collect();
        status.push_str(&crate::tr!(
            " · 경고 {}개: {shown}",
            " · {} warnings: {shown}",
            report.warnings.len()
        ));
    }
    if kind == JobKind::Move && report.overwritten > 0 {
        status.push_str(&crate::tr!(
            " · 덮어쓴 파일 {}개는 되돌릴 수 없음",
            " · {} overwritten files cannot be undone",
            report.overwritten
        ));
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyModifiers;
    use std::ffi::OsStr;
    use std::fs;
    use tempfile::TempDir;

    fn key(code: KeyCode, kind: KeyEventKind) -> KeyEvent {
        KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(key(code, KeyEventKind::Press));
    }

    /// Layout: .., adir, bdir, f.txt (+ hidden .h). adir contains inner.txt.
    fn fixture() -> (TempDir, App) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("adir")).unwrap();
        fs::create_dir(root.join("bdir")).unwrap();
        fs::write(root.join("adir/inner.txt"), "x").unwrap();
        fs::write(root.join("f.txt"), "x").unwrap();
        fs::write(root.join(".h"), "x").unwrap();
        let app = App::new(root.to_path_buf(), root.to_path_buf());
        (tmp, app)
    }

    fn name_at(app: &App, i: usize) -> String {
        app.panels[i]
            .current()
            .map(|e| e.name.clone())
            .unwrap_or_default()
    }

    // ---- HDIR-17/25: config wiring ----

    fn config_with(text: &str) -> TempDir {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("config.toml"), text).unwrap();
        d
    }

    fn configured(text: &str, colorterm: Option<&str>) -> (TempDir, App) {
        let (t, mut app) = fixture();
        let cfg = config_with(text);
        app.configure(Some(cfg.path().to_path_buf()), colorterm);
        (t, app)
        // `cfg` lives only as long as the files are read at configure time
    }

    #[test]
    fn configure_applies_theme_for_current_mode() {
        let (_t, mut app) = configured(
            "[theme]\nclassic = \"dark\"\ndev = \"light\"\n",
            Some("truecolor"),
        );
        assert_eq!(app.mode, crate::config::Mode::Classic);
        assert_eq!(app.theme, theme::builtin("dark").unwrap());
        app.set_mode(crate::config::Mode::Dev);
        assert_eq!(app.theme, theme::builtin("light").unwrap());
        app.set_mode(crate::config::Mode::Classic);
        assert_eq!(app.theme.name, "dark");
    }

    #[test]
    fn the_config_lang_switches_the_screen_language_and_auto_restores_it() {
        use crate::i18n::{Lang, lang, with_lang};
        with_lang(Lang::Ko, || {
            let (_t, mut app) = configured("lang = \"en\"\n", None);
            assert_eq!(lang(), Lang::En);
            app.open_help();
            assert_eq!(app.screen.as_ref().unwrap().title, "Help");
            let (_t, _app) = configured("lang = \"auto\"\n", None);
            assert_eq!(lang(), Lang::Ko, "auto goes back to the startup language");
        });
    }

    #[test]
    fn without_truecolor_theme_is_mapped_to_256() {
        let (_t, app) = configured("", Some("256color"));
        assert_eq!(app.theme, theme::builtin("mdir").unwrap().to_256());
        assert!(matches!(app.theme.bg, ratatui::style::Color::Indexed(_)));
        let (_t, app) = configured("", None);
        assert!(matches!(app.theme.bg, ratatui::style::Color::Indexed(_)));
        let (_t, app) = configured("", Some("24bit"));
        assert!(matches!(app.theme.bg, ratatui::style::Color::Rgb(..)));
    }

    #[test]
    fn startup_status_shows_first_warning_and_count() {
        let (_t, app) = configured(
            "[theme]\nclassic = \"nope\"\n[keys.bind]\nfrob = \"F5\"\n",
            Some("truecolor"),
        );
        let st = app.status.clone().unwrap();
        assert!(st.starts_with("설정 경고: "), "{st}");
        assert!(st.contains("(외 1개)"), "{st}");
        assert_eq!(app.settings.warnings.len(), 2);
        assert_eq!(app.theme.name, "mdir", "unknown theme falls back");
    }

    #[test]
    fn startup_without_config_has_no_status_or_warning() {
        let (_t, mut app) = fixture();
        let empty = tempfile::tempdir().unwrap();
        app.configure(Some(empty.path().to_path_buf()), Some("truecolor"));
        assert!(app.status.is_none());
        assert!(app.settings.warnings.is_empty());
        assert_eq!(app.config_dir.as_deref(), Some(empty.path()));
    }

    #[test]
    fn broken_config_falls_back_to_defaults_with_warning() {
        let (_t, app) = configured("[theme\n", Some("truecolor"));
        assert_eq!(app.theme.name, "mdir");
        assert!(app.status.as_deref().unwrap().contains("config.toml"));
    }

    // ---- HDIR-19: keymap-driven dispatch ----

    fn press_mods(app: &mut App, code: KeyCode, mods: KeyModifiers) {
        app.handle_key(KeyEvent::new_with_kind(code, mods, KeyEventKind::Press));
    }

    #[test]
    fn user_remap_copy_to_c_moves_copy_off_f5() {
        let (_t, mut app) = configured("[keys.bind]\ncopy = [\"c\"]\n", Some("truecolor"));
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_none(), "F5 must no longer copy");
        press(&mut app, KeyCode::Char('c'));
        assert!(matches!(
            app.dialog,
            Some((
                _,
                PendingAction::Transfer {
                    kind: JobKind::Copy,
                    ..
                }
            ))
        ));
    }

    #[test]
    fn empty_binding_disables_the_action() {
        let (_t, mut app) = fixture();
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::F(3));
        assert!(app.viewer.is_some(), "default: view is bound");
        let (_t, mut app) = configured("[keys.bind]\nview = []\n", Some("truecolor"));
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::F(3));
        assert!(
            app.viewer.is_none() && app.status.is_none(),
            "{:?}",
            app.status
        );
    }

    #[test]
    fn alt_digit_fallbacks_and_shift_f6_come_from_the_keymap() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Down);
        press_mods(&mut app, KeyCode::Char('5'), KeyModifiers::ALT);
        assert!(matches!(
            app.dialog,
            Some((
                _,
                PendingAction::Transfer {
                    kind: JobKind::Copy,
                    ..
                }
            ))
        ));
        press(&mut app, KeyCode::Esc);
        press_mods(&mut app, KeyCode::F(6), KeyModifiers::SHIFT);
        assert!(matches!(
            app.dialog,
            Some((_, PendingAction::Rename { .. }))
        ));
    }

    #[test]
    fn vim_preset_navigates_with_jk_and_quits_with_q() {
        let (_t, mut app) = configured("[keys]\npreset = \"vim\"\n", Some("truecolor"));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.panels[0].cursor, 1);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.panels[0].cursor, 0);
    }

    #[test]
    fn quit_no_cd_and_toggle_mode_actions() {
        let (_t, mut app) = fixture();
        press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(app.mode, Mode::Dev);
        press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(app.mode, Mode::Classic);
        press_mods(&mut app, KeyCode::F(10), KeyModifiers::SHIFT);
        assert!(!app.running);
    }

    #[test]
    fn dialog_confirm_and_cancel_keys_are_remappable() {
        let (_t, mut app) = configured(
            "[keys.dialog]\nconfirm = [\"Enter\", \"Ctrl+Y\"]\ncancel = [\"Esc\", \"Ctrl+G\"]\n",
            Some("truecolor"),
        );
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::F(8));
        assert!(matches!(app.dialog, Some((Dialog::Confirm { .. }, _))));
        press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::CONTROL);
        assert!(app.dialog.is_none(), "Ctrl+G cancels");
        assert!(app.task.is_none());
        press(&mut app, KeyCode::F(8));
        press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert!(app.dialog.is_none());
        assert!(app.task.is_some(), "Ctrl+Y confirmed the trash move");
    }

    #[test]
    fn text_input_keys_stay_raw_even_if_bound_in_dialog_context() {
        let (_t, mut app) = configured(
            "[keys.dialog]\ncancel = [\"Esc\", \"q\"]\n",
            Some("truecolor"),
        );
        press(&mut app, KeyCode::F(7));
        press(&mut app, KeyCode::Char('q'));
        match &app.dialog {
            Some((Dialog::Input { value, .. }, _)) => assert_eq!(value, "q"),
            other => panic!("input dialog must stay open: {other:?}"),
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none());
    }

    #[test]
    fn trash_view_keys_come_from_the_trash_context() {
        let (_t, mut app, _f) = fixture_trash();
        let cfg = config_with("[keys.trash]\ncancel = [\"x\"]\n");
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        enter_trash(&mut app);
        press(&mut app, KeyCode::Esc);
        assert!(app.trash_views[0].is_some(), "Esc no longer closes");
        press(&mut app, KeyCode::Char('x'));
        assert!(app.trash_views[0].is_none());
    }

    // ---- HDIR-20: help, key settings, reload ----

    fn draw_text(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    // wide glyphs are followed by a filler cell
                    x += if unicode_width::UnicodeWidthStr::width(sym) > 1 {
                        2
                    } else {
                        1
                    };
                }
                row
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn page_text(app: &App) -> String {
        app.screen.as_ref().unwrap().lines.join("\n")
    }

    #[test]
    fn f1_opens_the_help_screen_and_esc_closes_it() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        assert!(app.screen.is_some());
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("도움말"), "{text}");
        assert!(text.contains("F5, Alt+5"), "{text}");
        press(&mut app, KeyCode::Esc);
        assert!(app.screen.is_none());
        assert!(app.running);
    }

    #[test]
    fn help_screen_takes_all_keys_and_scrolls() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(1));
        draw_text(&mut app, 80, 10);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.screen.as_ref().unwrap().scroll, 1);
        assert_eq!(app.panels[0].cursor, 0, "panel must not move");
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_none(), "no copy dialog from help");
        press(&mut app, KeyCode::End);
        assert!(app.screen.as_ref().unwrap().scroll > 1);
        press(&mut app, KeyCode::Char('q'));
        assert!(app.screen.is_none());
        assert!(app.running, "q only closes the help");
    }

    #[test]
    fn help_is_generated_from_the_current_keymap() {
        let (_t, mut app) = configured("[keys.bind]\ncopy = [\"c\"]\n", Some("truecolor"));
        press(&mut app, KeyCode::F(1));
        let text = page_text(&app);
        let copy = text.lines().find(|l| l.contains("복사")).unwrap();
        assert!(copy.contains('c') && !copy.contains("F5"), "{copy}");
    }

    #[test]
    fn key_settings_view_shows_path_and_bindings() {
        let cfg = config_with("[keys.bind]\ncopy = [\"c\"]\n");
        let (_t, mut app) = fixture();
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        app.open_key_settings();
        let text = page_text(&app);
        assert!(
            text.contains(&cfg.path().join("config.toml").display().to_string()),
            "{text}"
        );
        assert!(text.contains("키 프리셋: mdir"));
        assert!(text.lines().any(|l| l.contains("복사") && l.contains('c')));
        press(&mut app, KeyCode::Esc);
        assert!(app.screen.is_none());
    }

    #[test]
    fn reload_applies_theme_keys_and_assoc_immediately() {
        let cfg = config_with("");
        let (_t, mut app) = fixture();
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        assert_eq!(app.theme.name, "mdir");
        fs::write(
            cfg.path().join("config.toml"),
            "[theme]\nclassic = \"dark\"\n[keys.bind]\ncopy = [\"c\"]\n[[assoc]]\next = [\"md\"]\ncmd = \"cat {}\"\n",
        )
        .unwrap();
        press(&mut app, KeyCode::Down);
        app.reload_config();
        settle_task(&mut app);
        assert_eq!(app.theme.name, "dark");
        assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_none());
        press(&mut app, KeyCode::Char('c'));
        assert!(app.dialog.is_some());
        assert!(
            app.settings
                .assoc
                .find(std::ffi::OsStr::new("a.md"))
                .is_some()
        );
    }

    #[test]
    fn reload_keeps_mode_and_reports_warnings() {
        let cfg = config_with("");
        let (_t, mut app) = fixture();
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        app.set_mode(Mode::Dev);
        fs::write(
            cfg.path().join("config.toml"),
            "[theme]\ndev = \"light\"\nclassic = \"nope\"\n[keys.bind]\nfrob = \"F5\"\n",
        )
        .unwrap();
        app.reload_config();
        settle_task(&mut app);
        assert_eq!(app.mode, Mode::Dev);
        assert_eq!(app.theme.name, "light");
        let st = app.status.clone().unwrap();
        assert!(
            st.starts_with("설정 경고: ") && st.contains("(외 1개)"),
            "{st}"
        );
    }

    #[test]
    fn warnings_view_lists_every_warning() {
        let cfg = config_with("[theme]\nclassic = \"nope\"\n[keys.bind]\nfrob = \"F5\"\n");
        let (_t, mut app) = fixture();
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        app.open_warnings();
        let text = page_text(&app);
        assert!(text.contains("nope") && text.contains("frob"), "{text}");
        let (_t, mut app) = fixture();
        app.open_warnings();
        assert!(page_text(&app).contains("경고 없음"));
    }

    // ---- HDIR-16 (F9 menu) / HDIR-24: theme selection ----

    /// App with a live config dir (kept alive by the returned guard).
    fn app_with_dir(text: &str) -> (TempDir, TempDir, App) {
        let (t, mut app) = fixture();
        let cfg = config_with(text);
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        (t, cfg, app)
    }

    fn menu_items(app: &App) -> Vec<String> {
        app.menu.as_ref().unwrap().menu.items.clone()
    }

    fn pick(app: &mut App, label: &str) {
        let idx = menu_items(app)
            .iter()
            .position(|i| i.starts_with(label))
            .unwrap_or_else(|| panic!("no item {label}: {:?}", menu_items(app)));
        let cur = app.menu.as_ref().unwrap().menu.cursor;
        for _ in 0..cur {
            press(app, KeyCode::Up);
        }
        for _ in 0..idx {
            press(app, KeyCode::Down);
        }
        press(app, KeyCode::Enter);
    }

    #[test]
    fn f9_opens_the_menu_with_the_listed_items_and_esc_or_f9_closes() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(9));
        assert_eq!(
            menu_items(&app),
            [
                "테마 선택",
                "숨김 파일 보기 토글",
                "키 설정 보기",
                "설정 다시 읽기",
                "설정 경고 보기",
                "연결 프로그램 선택",
                "즐겨찾기 (F11)",
                "최근 경로 (F12)",
                "디렉터리 트리 (Alt+F10)",
                "정렬 (Ctrl+S)",
                "파일 찾기 (Alt+F7)",
                "이름 일괄 변경 (Ctrl+R)",
                "파일 내용 비교 (Ctrl+K)",
                "폴더 비교 (Ctrl+Y)",
                "빠른 보기 (Ctrl+Q)",
                "열 구성 전환 (Ctrl+L)",
                "작업 목록 (Alt+J)"
            ]
        );
        let text = draw_text(&mut app, 80, 24);
        assert!(
            text.contains("테마 선택") && text.contains("설정 경고 보기"),
            "{text}"
        );
        press(&mut app, KeyCode::Esc);
        assert!(app.menu.is_none());
        press(&mut app, KeyCode::F(9));
        press(&mut app, KeyCode::F(9));
        assert!(app.menu.is_none(), "F9 toggles the menu");
    }

    #[test]
    fn menu_captures_navigation_keys() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(9));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1);
        assert_eq!(app.panels[0].cursor, 0);
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_none());
        assert!(app.menu.is_some());
    }

    #[test]
    fn menu_warning_item_shows_count() {
        let (_t, _c, mut app) = app_with_dir("[theme]\nclassic = \"nope\"\n");
        press(&mut app, KeyCode::F(9));
        assert_eq!(menu_items(&app)[4], "설정 경고 보기 (1)");
    }

    #[test]
    fn menu_toggle_hidden_item_toggles_and_closes() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(9));
        pick(&mut app, "숨김 파일");
        assert!(app.menu.is_none());
        settle(&mut app);
        assert!(app.panels[0].entries.iter().any(|e| e.name == ".h"));
    }

    #[test]
    fn menu_key_settings_and_warnings_open_pages() {
        let (_t, _c, mut app) = app_with_dir("[theme]\nclassic = \"nope\"\n");
        press(&mut app, KeyCode::F(9));
        pick(&mut app, "키 설정 보기");
        assert!(app.menu.is_none());
        assert!(page_text(&app).contains("설정 파일:"));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::F(9));
        pick(&mut app, "설정 경고 보기");
        assert!(page_text(&app).contains("nope"));
    }

    #[test]
    fn menu_reload_item_reloads_and_closes() {
        let (_t, cfg, mut app) = app_with_dir("");
        fs::write(
            cfg.path().join("config.toml"),
            "[theme]\nclassic = \"dark\"\n",
        )
        .unwrap();
        press(&mut app, KeyCode::F(9));
        pick(&mut app, "설정 다시 읽기");
        settle_task(&mut app);
        assert!(app.menu.is_none());
        assert_eq!(app.theme.name, "dark");
        assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
    }

    fn open_theme_menu(app: &mut App) {
        press(app, KeyCode::F(9));
        pick(app, "테마 선택");
    }

    #[test]
    fn theme_menu_lists_builtin_then_user_themes_with_cursor_on_current() {
        let (_t, cfg, mut app) = app_with_dir("[theme]\nclassic = \"dark\"\n");
        fs::create_dir(cfg.path().join("themes")).unwrap();
        fs::write(cfg.path().join("themes/mine.toml"), "base = \"dark\"\n").unwrap();
        fs::write(
            cfg.path().join("themes/dark.toml"),
            "[colors]\nbg = \"#010203\"\n",
        )
        .unwrap();
        app.reload_config();
        settle_task(&mut app);
        open_theme_menu(&mut app);
        let items = menu_items(&app);
        assert_eq!(
            items,
            ["mdir", "mdir-red", "mdir-green", "dark", "light", "mine"],
            "built-ins first, user themes after; same name is listed once"
        );
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 3, "current theme");
    }

    #[test]
    fn theme_cursor_move_previews_and_esc_restores() {
        let (_t, cfg, mut app) = app_with_dir("");
        let before = fs::read_to_string(cfg.path().join("config.toml")).unwrap();
        open_theme_menu(&mut app);
        assert_eq!(app.theme.name, "mdir");
        press(&mut app, KeyCode::Down);
        assert_eq!(app.theme.name, "mdir-red");
        press(&mut app, KeyCode::Down);
        assert_eq!(app.theme.name, "mdir-green");
        press(&mut app, KeyCode::Esc);
        assert!(app.menu.is_none());
        assert_eq!(app.theme.name, "mdir", "Esc restores the previous theme");
        assert_eq!(app.settings.config.theme.classic, "mdir");
        assert_eq!(
            fs::read_to_string(cfg.path().join("config.toml")).unwrap(),
            before
        );
    }

    #[test]
    fn theme_enter_saves_for_the_current_mode_preserving_the_file() {
        let (_t, cfg, mut app) = app_with_dir("# mine\n[keys]\npreset = \"mdir\"\n");
        open_theme_menu(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down); // dark
        press(&mut app, KeyCode::Enter);
        settle_task(&mut app);
        assert!(app.menu.is_none());
        assert_eq!(app.theme.name, "dark");
        assert_eq!(app.settings.config.theme.classic, "dark");
        assert_eq!(app.settings.config.theme.dev, "mdir");
        let saved = fs::read_to_string(cfg.path().join("config.toml")).unwrap();
        assert!(
            saved.starts_with("# mine\n[keys]\npreset = \"mdir\"\n"),
            "{saved}"
        );
        assert!(saved.contains("[theme]\nclassic = \"dark\""), "{saved}");
        assert!(app.status.as_deref().unwrap().contains("dark"));
        // survives a reload from disk
        app.reload_config();
        settle_task(&mut app);
        assert_eq!(app.theme.name, "dark");
    }

    #[test]
    fn theme_save_targets_dev_key_in_dev_mode_and_keeps_classic() {
        let (_t, cfg, mut app) = app_with_dir("[theme]\nclassic = \"light\"\n");
        app.set_mode(Mode::Dev);
        open_theme_menu(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter); // mdir-red
        settle_task(&mut app);
        assert_eq!(app.theme.name, "mdir-red");
        app.set_mode(Mode::Classic);
        assert_eq!(app.theme.name, "light", "classic untouched");
        let (c, w) = config::load_config(Some(cfg.path()));
        assert!(w.is_empty());
        assert_eq!(
            (c.theme.classic.as_str(), c.theme.dev.as_str()),
            ("light", "mdir-red")
        );
    }

    #[test]
    fn theme_preview_honors_256_color_fallback() {
        let (_t, mut app) = fixture();
        app.configure(None, Some("256color"));
        open_theme_menu(&mut app);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.theme, theme::builtin("mdir-red").unwrap().to_256());
    }

    #[test]
    fn icons_follow_the_setting_at_startup_and_on_reload() {
        let cfg = config_with("icons = \"nerd\"\n");
        let (_t, mut app) = fixture();
        assert!(!app.icons_on);
        app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
        assert!(app.icons_on);
        fs::write(cfg.path().join("config.toml"), "icons = \"none\"\n").unwrap();
        app.reload_config();
        settle_task(&mut app);
        assert!(!app.icons_on);
        // the resolver gets the parsed setting, so `auto` can say yes
        app.icons_resolve = |m| m == crate::icons::IconMode::Auto;
        fs::write(cfg.path().join("config.toml"), "").unwrap();
        app.reload_config();
        settle_task(&mut app);
        assert!(app.icons_on);
    }

    #[test]
    fn the_reload_result_carries_icons_resolved_off_the_ui_thread() {
        static RESOLVED_ON: std::sync::Mutex<Option<std::thread::ThreadId>> =
            std::sync::Mutex::new(None);
        let cfg = config_with("");
        let (_t, mut app) = fixture();
        app.configure(Some(cfg.path().to_path_buf()), None);
        app.icons_resolve = |_| {
            *RESOLVED_ON.lock().unwrap() = Some(std::thread::current().id());
            true
        };
        assert!(!app.icons_on);
        app.reload_config();
        settle_task(&mut app);
        assert!(app.icons_on);
        let on = RESOLVED_ON.lock().unwrap().expect("resolver ran");
        assert_ne!(on, std::thread::current().id());
    }

    #[test]
    fn reload_config_runs_on_the_background_runner() {
        let (_t, cfg, mut app) = app_with_dir("");
        fs::write(
            cfg.path().join("config.toml"),
            "[theme]\nclassic = \"dark\"\n",
        )
        .unwrap();
        app.reload_config();
        assert!(app.task.is_some(), "IO runs on a worker");
        assert_eq!(app.status.as_deref(), Some("설정 읽는 중…"));
        assert_eq!(app.theme.name, "mdir", "applied only from tick()");
        settle_task(&mut app);
        assert_eq!(app.theme.name, "dark");
        assert_eq!(app.status.as_deref(), Some("설정을 다시 읽었음"));
    }

    #[test]
    fn theme_commit_saves_on_the_background_runner() {
        let (_t, cfg, mut app) = app_with_dir("");
        open_theme_menu(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.task.is_some(), "save runs on a worker");
        assert_eq!(app.status.as_deref(), Some("테마 저장 중…"));
        assert_eq!(app.theme.name, "mdir-red", "applied in memory at once");
        settle_task(&mut app);
        assert_eq!(app.status.as_deref(), Some("테마 저장: mdir-red (classic)"));
        let (c, _) = config::load_config(Some(cfg.path()));
        assert_eq!(c.theme.classic, "mdir-red");
    }

    #[test]
    fn theme_preview_does_no_io_and_starts_no_task() {
        let (_t, _cfg, mut app) = app_with_dir("");
        open_theme_menu(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert!(app.task.is_none());
        assert_eq!(app.theme.name, "mdir-green");
    }

    #[test]
    fn config_io_is_refused_while_another_task_runs() {
        let (_t, cfg, mut app) = app_with_dir("");
        let (_tx, rx) = std::sync::mpsc::channel();
        app.task = Some(BgTask {
            rx,
            kind: BgKind::Undo,
        });
        fs::write(
            cfg.path().join("config.toml"),
            "[theme]\nclassic = \"dark\"\n",
        )
        .unwrap();
        app.reload_config();
        assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
        assert_eq!(app.theme.name, "mdir");
        open_theme_menu(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
        assert_eq!(app.theme.name, "mdir", "nothing half-applied");
        assert_eq!(app.settings.config.theme.classic, "mdir");
    }

    #[test]
    fn theme_save_failure_is_reported_and_theme_stays_for_the_session() {
        let (_t, mut app) = fixture(); // no config dir
        open_theme_menu(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle_task(&mut app);
        assert!(
            app.status.as_deref().unwrap().contains("저장 실패"),
            "{:?}",
            app.status
        );
        assert_eq!(app.theme.name, "mdir-red");
    }

    #[test]
    fn menu_keys_are_remappable() {
        let (_t, _c, mut app) = app_with_dir("[keys.menu]\ncancel = [\"x\"]\n");
        press(&mut app, KeyCode::F(9));
        press(&mut app, KeyCode::Esc);
        assert!(app.menu.is_some(), "Esc was rebound away");
        press(&mut app, KeyCode::Char('x'));
        assert!(app.menu.is_none());
    }

    #[test]
    fn new_app_is_running() {
        let (_t, app) = fixture();
        assert!(app.running);
        assert_eq!(app.active, 0);
        assert!(!app.shell.is_empty());
    }

    #[test]
    fn f10_quits() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(10));
        assert!(!app.running);
    }

    #[test]
    fn q_quits() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.running);
    }

    #[test]
    fn repeat_is_handled() {
        let (_t, mut app) = fixture();
        app.handle_key(key(KeyCode::Char('q'), KeyEventKind::Repeat));
        assert!(!app.running);
    }

    #[test]
    fn other_keys_do_not_quit() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Char('x'));
        press(&mut app, KeyCode::F(1));
        press(&mut app, KeyCode::Enter);
        assert!(app.running);
    }

    #[test]
    fn release_events_are_ignored() {
        let (_t, mut app) = fixture();
        app.handle_key(key(KeyCode::Char('q'), KeyEventKind::Release));
        app.handle_key(key(KeyCode::F(10), KeyEventKind::Release));
        app.handle_key(key(KeyCode::Down, KeyEventKind::Release));
        app.handle_key(key(KeyCode::Tab, KeyEventKind::Release));
        assert!(app.running);
        assert_eq!(app.panels[0].cursor, 0);
        assert_eq!(app.active, 0);
    }

    #[test]
    fn tab_toggles_active_and_keys_affect_only_active() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.active, 1);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panels[1].cursor, 1);
        assert_eq!(app.panels[0].cursor, 0);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.active, 0);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panels[0].cursor, 2);
        assert_eq!(app.panels[1].cursor, 1);
    }

    #[test]
    fn active_and_other_panel_accessors() {
        let (_t, mut app) = fixture();
        app.panels[1].cursor = 2;
        assert_eq!(app.active_panel().cursor, 0);
        assert_eq!(app.other_panel().cursor, 2);
        app.active_panel_mut().cursor = 1;
        assert_eq!(app.panels[0].cursor, 1);
    }

    #[test]
    fn navigation_keys_move_cursor() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Down);
        assert_eq!(name_at(&app, 0), "adir");
        press(&mut app, KeyCode::Up);
        assert_eq!(name_at(&app, 0), "..");
        press(&mut app, KeyCode::End);
        assert_eq!(name_at(&app, 0), "f.txt");
        press(&mut app, KeyCode::Home);
        assert_eq!(app.panels[0].cursor, 0);
        app.page_height = 2;
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.panels[0].cursor, 2);
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.panels[0].cursor, 0);
    }

    #[test]
    fn enter_dir_and_backspace_returns_to_it() {
        let (tmp, mut app) = fixture();
        let root = crate::platform::canonicalize(tmp.path()).unwrap();
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("adir"));
        assert_eq!(app.panels[1].cwd, root);
        press(&mut app, KeyCode::Backspace);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root);
        assert_eq!(name_at(&app, 0), "adir");
    }

    #[test]
    fn navigation_clears_status() {
        let (_t, mut app) = fixture();
        app.status = Some("old".into());
        press(&mut app, KeyCode::Down);
        assert_eq!(app.status, None);
    }

    #[test]
    fn space_toggles_selection_and_advances() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Char(' '));
        assert!(app.panels[0].selected.contains(OsStr::new("adir")));
        assert_eq!(name_at(&app, 0), "bdir");
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char(' '));
        assert!(!app.panels[0].selected.contains(OsStr::new("adir")));
    }

    #[test]
    fn space_on_parent_does_not_select() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Char(' '));
        assert!(app.panels[0].selected.is_empty());
    }

    #[test]
    fn insert_selects_like_space() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Insert);
        assert!(app.panels[0].selected.contains(OsStr::new("adir")));
        assert_eq!(name_at(&app, 0), "bdir");
        let (_t2, mut app2) = fixture();
        press(&mut app2, KeyCode::Insert);
        assert!(app2.panels[0].selected.is_empty());
    }

    #[test]
    fn a_drive_picked_in_the_location_menu_opens_its_root() {
        let (t, mut app) = fixture();
        let (c, d) = (t.path().join("adir"), t.path().join("bdir"));
        app.drives = vec![c.clone(), d.clone()];
        press_mods(&mut app, KeyCode::F(2), KeyModifiers::ALT);
        let items = app.menu.as_ref().expect("location menu").menu.items.clone();
        assert_eq!(items[0], "로컬");
        assert!(items[2].starts_with(&d.display().to_string()), "{items:?}");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert!(app.menu.is_none());
        assert_eq!(app.panels[1].cwd, d);
        assert_ne!(app.panels[0].cwd, d, "the other panel stays");
    }

    #[test]
    fn selected_or_current_variants() {
        let (_t, mut app) = fixture();
        assert!(app.selected_or_current().is_empty()); // on ..
        press(&mut app, KeyCode::End);
        assert_eq!(app.selected_or_current(), vec![OsString::from("f.txt")]);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // adir
        press(&mut app, KeyCode::Down); // skip bdir
        press(&mut app, KeyCode::Char(' ')); // f.txt
        press(&mut app, KeyCode::Home);
        assert_eq!(
            app.selected_or_current(),
            vec![OsString::from("adir"), OsString::from("f.txt")]
        );
    }

    #[test]
    fn hidden_toggle_drops_hidden_selection_from_selected_or_current() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Char('.')); // show hidden: .., adir, bdir, .h, f.txt
        settle(&mut app);
        for _ in 0..3 {
            press(&mut app, KeyCode::Down); // .h
        }
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.selected_or_current(), vec![OsString::from(".h")]);
        press(&mut app, KeyCode::Char('.')); // hide again
        settle(&mut app);
        assert!(app.active_panel().selected.is_empty());
        let cur = app.active_panel().current().unwrap().os_name.clone();
        assert_eq!(app.selected_or_current(), vec![cur]);
    }

    #[test]
    fn handle_event_reports_whether_redraw_needed() {
        let (_t, mut app) = fixture();
        assert!(app.handle_event(Event::Key(key(KeyCode::Down, KeyEventKind::Press))));
        assert!(app.handle_event(Event::Resize(80, 24)));
        assert!(!app.handle_event(Event::Key(key(KeyCode::Down, KeyEventKind::Release))));
        assert!(!app.handle_event(Event::FocusGained));
        assert_eq!(app.panels[0].cursor, 1);
    }

    #[test]
    fn dot_toggles_hidden_on_active_only() {
        let (_t, mut app) = fixture();
        let before = app.panels[0].show_hidden;
        press(&mut app, KeyCode::Char('.'));
        assert_ne!(app.panels[0].show_hidden, before);
        assert_eq!(app.panels[1].show_hidden, before);
    }

    #[test]
    fn draw_renders_both_panels_and_stores_page_height() {
        let (_t, mut app) = fixture();
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        assert_eq!(app.page_height, 18);
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("[ UpDir ]"));
        let dir_name = app.panels[0]
            .cwd
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(text.matches(dir_name.as_str()).count() >= 2);
    }

    // ---- HDIR-8: mkdir / rename / trash ----

    use std::sync::{Arc, Mutex};

    use crate::trash::{FakeTrash, TrashBackend};

    type Fake = Arc<FakeTrash>;

    fn fixture_trash() -> (TempDir, App, Fake) {
        fixture_with(FakeTrash::new())
    }

    fn fixture_with(fake: FakeTrash) -> (TempDir, App, Fake) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("adir")).unwrap();
        fs::write(root.join("f.txt"), "x").unwrap();
        fs::write(root.join("g.txt"), "x").unwrap();
        let fake: Fake = Arc::new(fake);
        let app = App::with_trash(root.to_path_buf(), root.to_path_buf(), fake.clone());
        (tmp, app, fake)
    }

    fn type_str(app: &mut App, s: &str) {
        for c in s.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    #[test]
    fn f7_creates_korean_dir_and_moves_cursor() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        assert!(app.dialog.is_some());
        type_str(&mut app, "새폴더");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(app.dialog.is_none());
        assert!(tmp.path().join("새폴더").is_dir());
        settle(&mut app);
        assert_eq!(name_at(&app, 0), "새폴더");
        assert_eq!(app.status.as_deref(), Some("폴더 생성: 새폴더"));
    }

    #[test]
    fn f7_esc_cancels() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        type_str(&mut app, "zz");
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none());
        assert!(!tmp.path().join("zz").exists());
        assert_eq!(app.status, None);
    }

    #[test]
    fn f7_mkdir_runs_on_worker_then_focuses_new_dir() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        type_str(&mut app, "새폴더");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("폴더 생성 중…"));
        assert!(app.task.is_some());
        wait_idle(&mut app);
        settle(&mut app);
        assert!(tmp.path().join("새폴더").is_dir());
        assert_eq!(app.status.as_deref(), Some("폴더 생성: 새폴더"));
        assert_eq!(app.undo.len(), 1);
        assert_eq!(app.active_panel().current().unwrap().os_name, "새폴더");
    }

    #[test]
    fn f2_rename_runs_on_worker() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::F(2));
        for _ in 0..5 {
            press(&mut app, KeyCode::Backspace);
        }
        type_str(&mut app, "z.txt");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("이름 변경 중…"));
        assert!(app.task.is_some());
        wait_idle(&mut app);
        settle(&mut app);
        assert!(tmp.path().join("z.txt").exists());
        assert_eq!(app.undo.len(), 1);
        assert_eq!(app.status.as_deref(), Some("이름 변경: z.txt"));
    }

    #[test]
    fn mkdir_is_refused_while_another_task_runs() {
        let (tmp, mut app, _f) = fixture_trash();
        let (_tx, rx) = std::sync::mpsc::channel();
        app.task = Some(BgTask {
            rx,
            kind: BgKind::Undo,
        });
        press(&mut app, KeyCode::F(7));
        type_str(&mut app, "nope");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
        assert!(!tmp.path().join("nope").exists());
    }

    #[test]
    fn f7_invalid_name_sets_error() {
        let (_t, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        type_str(&mut app, "a/b");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(app.dialog.is_none());
        assert!(app.status.as_deref().unwrap().starts_with("오류:"));
    }

    #[test]
    fn f2_renames_file() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::End); // g.txt
        press(&mut app, KeyCode::Up); // f.txt
        press(&mut app, KeyCode::F(2));
        match &app.dialog.as_ref().unwrap().0 {
            crate::dialog::Dialog::Input { value, .. } => assert_eq!(value, "f.txt"),
            d => panic!("{d:?}"),
        }
        for _ in 0..5 {
            press(&mut app, KeyCode::Backspace);
        }
        type_str(&mut app, "h.txt");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(!tmp.path().join("f.txt").exists());
        assert!(tmp.path().join("h.txt").exists());
        settle(&mut app);
        assert_eq!(name_at(&app, 0), "h.txt");
    }

    #[test]
    fn shift_f6_also_renames() {
        let (_t, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::Down);
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::F(6),
            KeyModifiers::SHIFT,
            KeyEventKind::Press,
        ));
        assert!(app.dialog.is_some());
    }

    #[test]
    fn f2_on_parent_does_nothing() {
        let (_t, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(2));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn f2_rename_to_existing_errors() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::End); // g.txt
        press(&mut app, KeyCode::F(2));
        for _ in 0..5 {
            press(&mut app, KeyCode::Backspace);
        }
        type_str(&mut app, "f.txt");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(app.status.as_deref().unwrap().starts_with("오류:"));
        assert!(tmp.path().join("g.txt").exists());
    }

    #[test]
    fn f8_trashes_selection_after_confirm() {
        let (tmp, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Char(' ')); // on .. : no-op select, moves to adir
        press(&mut app, KeyCode::Char(' ')); // adir
        press(&mut app, KeyCode::Char(' ')); // f.txt
        press(&mut app, KeyCode::F(8));
        assert!(app.dialog.is_some());
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        wait_idle(&mut app);
        let got = fake.trashed.lock().unwrap().clone();
        assert_eq!(got, vec![root.join("adir"), root.join("f.txt")]);
        assert!(app.panels[0].selected.is_empty());
        assert_eq!(app.status.as_deref(), Some("휴지통: 2개"));
        let _ = tmp;
    }

    #[test]
    fn f8_cancel_with_n() {
        let (_t, mut app, fake) = fixture_trash();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Char('n'));
        assert!(app.dialog.is_none());
        assert!(fake.trashed.lock().unwrap().is_empty());
    }

    #[test]
    fn f8_on_parent_no_dialog() {
        let (_t, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(8));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn dialog_captures_keys() {
        let (_t, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('q'));
        assert!(app.running);
        assert_eq!(app.panels[0].cursor, 0);
        assert!(app.dialog.is_some());
    }

    #[test]
    fn other_panel_same_cwd_reloads_after_mkdir() {
        let (_t, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        type_str(&mut app, "nd");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        settle(&mut app);
        assert!(app.panels[1].entries.iter().any(|e| e.name == "nd"));
    }

    #[test]
    fn draw_with_dialog_shows_title() {
        let (_t, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        let buf = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buf.area.height {
            let mut x = 0;
            while x < buf.area.width {
                let sym = buf[(x, y)].symbol();
                text.push_str(sym);
                x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            }
        }
        assert!(text.contains("새 폴더"));
    }
    // ---- HDIR-10: undo ----

    fn ctrl_z(app: &mut App) {
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::Char('z'),
            KeyModifiers::CONTROL,
            KeyEventKind::Press,
        ));
    }

    #[test]
    fn ctrl_z_undoes_f7_mkdir_and_reloads() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::F(7));
        type_str(&mut app, "새폴더");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(tmp.path().join("새폴더").is_dir());
        settle(&mut app);
        assert!(app.panels[0].entries.iter().any(|e| e.name == "새폴더"));
        assert!(app.panels[1].entries.iter().any(|e| e.name == "새폴더"));
        ctrl_z(&mut app);
        wait_idle(&mut app);
        settle(&mut app);
        assert!(!tmp.path().join("새폴더").exists());
        assert!(app.panels[0].entries.iter().all(|e| e.name != "새폴더"));
        assert!(app.panels[1].entries.iter().all(|e| e.name != "새폴더"));
        assert_eq!(app.status.as_deref(), Some("되돌림: 폴더 생성 취소 새폴더"));
    }

    #[test]
    fn ctrl_z_undoes_f2_rename() {
        let (tmp, mut app, _f) = fixture_trash();
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Up); // f.txt
        press(&mut app, KeyCode::F(2));
        for _ in 0..5 {
            press(&mut app, KeyCode::Backspace);
        }
        type_str(&mut app, "h.txt");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        settle(&mut app);
        for panel in &app.panels {
            assert!(panel.entries.iter().any(|e| e.name == "h.txt"));
        }
        ctrl_z(&mut app);
        wait_idle(&mut app);
        settle(&mut app);
        assert!(tmp.path().join("f.txt").exists());
        assert!(!tmp.path().join("h.txt").exists());
        for panel in &app.panels {
            assert!(panel.entries.iter().any(|e| e.name == "f.txt"));
            assert!(panel.entries.iter().all(|e| e.name != "h.txt"));
        }
    }

    #[test]
    fn ctrl_z_empty_stack_status() {
        let (_t, mut app, _f) = fixture_trash();
        ctrl_z(&mut app);
        wait_idle(&mut app);
        assert_eq!(app.status.as_deref(), Some("되돌릴 작업 없음"));
    }

    // ---- HDIR-9: copy / move jobs ----

    /// left = src dir (a.txt, b.txt), right = empty dst dir.
    fn fixture_job() -> (TempDir, App) {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        let dst = tmp.path().join("dst");
        fs::create_dir(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("a.txt"), "A").unwrap();
        fs::write(src.join("b.txt"), "B").unwrap();
        let app = App::new(src, dst);
        (tmp, app)
    }

    fn wait_job(app: &mut App) {
        let start = std::time::Instant::now();
        while app.job.is_some() {
            app.tick();
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "job timeout"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Tick until neither a copy/move job nor a background task is running.
    fn wait_idle(app: &mut App) {
        let start = std::time::Instant::now();
        while app.job.is_some() || app.task.is_some() {
            app.tick();
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "idle timeout {:?} {:?}",
                app.queue
                    .rows()
                    .iter()
                    .map(|j| (j.id, j.state, j.asking))
                    .collect::<Vec<_>>(),
                app.pending_conflict.is_some()
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn wait_dialog(app: &mut App) {
        let start = std::time::Instant::now();
        while app.dialog.is_none() {
            app.tick();
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "dialog timeout"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Wait for a job's question and open it the way a user does for a job
    /// that was not just confirmed: Alt+J, then Enter on its row.
    fn wait_question(app: &mut App) {
        let start = std::time::Instant::now();
        while app.dialog.is_none() && app.pending_conflict.is_none() && app.pending_large.is_none()
        {
            app.tick();
            assert!(
                start.elapsed() < std::time::Duration::from_secs(5),
                "question timeout"
            );
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if app.dialog.is_none() {
            press_mods(app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(app, KeyCode::Enter);
        }
        assert!(app.dialog.is_some(), "the question did not open");
    }

    fn select_down(app: &mut App) {
        press(app, KeyCode::Down); // a.txt
    }

    #[test]
    fn f5_copies_to_other_panel() {
        let (tmp, mut app) = fixture_job();
        select_down(&mut app);
        press(&mut app, KeyCode::F(5));
        match &app.dialog.as_ref().unwrap().0 {
            Dialog::Input { value, .. } => {
                assert_eq!(value, &app.panels[1].cwd.to_string_lossy())
            }
            d => panic!("{d:?}"),
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.job.is_some());
        wait_job(&mut app);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "A"
        );
        assert!(tmp.path().join("src/a.txt").exists());
        assert!(app.status.as_deref().unwrap().starts_with("복사 완료"));
        settle(&mut app);
        assert!(app.panels[1].entries.iter().any(|e| e.name == "a.txt"));
    }

    #[test]
    fn f5_on_parent_is_noop() {
        let (_t, mut app) = fixture_job();
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_none());
        press(&mut app, KeyCode::F(6));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn f6_moves_and_undo_moves_back() {
        let (tmp, mut app) = fixture_job();
        select_down(&mut app);
        press(&mut app, KeyCode::F(6));
        press(&mut app, KeyCode::Enter);
        wait_job(&mut app);
        assert!(!tmp.path().join("src/a.txt").exists());
        assert!(tmp.path().join("dst/a.txt").exists());
        assert!(app.status.as_deref().unwrap().starts_with("이동 완료"));
        assert_eq!(app.undo.len(), 1);
        ctrl_z(&mut app);
        wait_idle(&mut app);
        assert!(tmp.path().join("src/a.txt").exists());
        assert!(!tmp.path().join("dst/a.txt").exists());
    }

    #[test]
    fn copy_selection_clears_selection() {
        let (_t, mut app) = fixture_job();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.active_panel().selected.len(), 2);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        wait_job(&mut app);
        assert!(app.panels[0].selected.is_empty());
        assert!(app.status.as_deref().unwrap().contains("2개"));
    }

    #[test]
    fn partial_copy_keeps_skipped_source_selected() {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
        app.panels[1].reload();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.active_panel().selected.len(), 2);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        wait_dialog(&mut app); // b.txt conflicts
        press(&mut app, KeyCode::Char('s'));
        wait_job(&mut app);
        let sel = &app.panels[0].selected;
        assert!(!sel.contains(OsStr::new("a.txt")));
        assert!(sel.contains(OsStr::new("b.txt")), "{sel:?}");
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
            "OLD"
        );
    }

    fn start_conflict(app: &mut App, tmp: &TempDir) {
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        app.panels[1].reload();
        select_down(app);
        press(app, KeyCode::F(5));
        press(app, KeyCode::Enter);
        wait_dialog(app);
    }

    #[test]
    fn conflict_dialog_skip_keeps_dest() {
        let (tmp, mut app) = fixture_job();
        start_conflict(&mut app, &tmp);
        match &app.dialog.as_ref().unwrap().0 {
            Dialog::Choice {
                title,
                message,
                options,
                ..
            } => {
                assert_eq!(title, "덮어쓰기 확인");
                // the question names the job it comes from
                assert_eq!(message.len(), 2, "{message:?}");
                assert_eq!(message[0], "이미 존재: a.txt");
                assert!(
                    message[1].starts_with("작업 #1: 복사 a.txt → "),
                    "{message:?}"
                );
                assert_eq!(options.len(), 5);
            }
            d => panic!("{d:?}"),
        }
        press(&mut app, KeyCode::Char('s'));
        wait_job(&mut app);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
    }

    #[test]
    fn conflict_dialog_overwrite_replaces() {
        let (tmp, mut app) = fixture_job();
        start_conflict(&mut app, &tmp);
        press(&mut app, KeyCode::Char('o'));
        wait_job(&mut app);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "A"
        );
    }

    #[test]
    fn overwrite_all_asks_only_once() {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
        app.panels[1].reload();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        wait_dialog(&mut app);
        press(&mut app, KeyCode::Right); // default Skip -> Overwrite all
        press(&mut app, KeyCode::Enter);
        let mut dialogs = 0;
        let start = std::time::Instant::now();
        while app.job.is_some() {
            app.tick();
            if app.dialog.is_some() {
                dialogs += 1;
                press(&mut app, KeyCode::Esc);
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(5));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(dialogs, 0);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "A"
        );
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
            "B"
        );
    }

    #[test]
    fn esc_in_conflict_dialog_cancels() {
        let (tmp, mut app) = fixture_job();
        start_conflict(&mut app, &tmp);
        press(&mut app, KeyCode::Esc);
        wait_job(&mut app);
        assert_eq!(app.status.as_deref(), Some("취소됨 (처리 0개)"));
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
    }

    #[test]
    fn invalid_dest_sets_error_and_no_job() {
        let (tmp, mut app) = fixture_job();
        select_down(&mut app);
        press(&mut app, KeyCode::F(5));
        for _ in 0..500 {
            press(&mut app, KeyCode::Backspace);
        }
        type_str(&mut app, "nope");
        press(&mut app, KeyCode::Enter);
        // Validated on the worker, not the UI thread.
        assert!(app.job.is_some());
        wait_job(&mut app);
        assert!(app.status.as_deref().unwrap().contains("대상 폴더 없음"));
        assert!(app.status.as_deref().unwrap().starts_with("오류:"));
        assert!(!tmp.path().join("src/nope").exists());
        assert!(!tmp.path().join("dst/a.txt").exists());
    }

    #[test]
    fn relative_dest_resolves_against_active_cwd() {
        let (tmp, mut app) = fixture_job();
        fs::create_dir(tmp.path().join("src/sub")).unwrap();
        app.panels[0].reload();
        press(&mut app, KeyCode::End); // b.txt is last? sub sorts first
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down); // a.txt (dirs first: sub, a.txt)
        assert_eq!(name_at(&app, 0), "a.txt");
        press(&mut app, KeyCode::F(5));
        for _ in 0..500 {
            press(&mut app, KeyCode::Backspace);
        }
        type_str(&mut app, "sub");
        press(&mut app, KeyCode::Enter);
        wait_job(&mut app);
        assert!(tmp.path().join("src/sub/a.txt").exists());
    }

    #[test]
    fn second_f5_while_running_opens_the_prompt_and_queues() {
        let (tmp, mut app) = fixture_job();
        start_conflict(&mut app, &tmp);
        app.dialog = None; // job stays blocked on the conflict
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_some(), "no longer refused: it asks where to");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::F(6));
        assert!(app.dialog.is_some());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.queue.waiting(), 0, "nothing was confirmed");
        // Esc with no dialog cancels the running job.
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.status.as_deref(), Some("취소 중…"));
        wait_job(&mut app);
        assert_eq!(app.status.as_deref(), Some("취소됨 (처리 0개)"));
    }

    #[test]
    fn panel_keys_work_while_job_runs() {
        let (tmp, mut app) = fixture_job();
        start_conflict(&mut app, &tmp);
        app.dialog = None;
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panels[0].cursor, 2);
        press(&mut app, KeyCode::Esc);
        wait_job(&mut app);
    }

    #[test]
    fn the_classic_clock_redraws_once_its_minute_passes() {
        fn at_9() -> std::time::SystemTime {
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(9 * 60)
        }
        fn at_9_30s() -> std::time::SystemTime {
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(9 * 60 + 30)
        }
        fn at_10() -> std::time::SystemTime {
            std::time::UNIX_EPOCH + std::time::Duration::from_secs(10 * 60)
        }
        let (_t, mut app) = fixture_job();
        app.clock = at_9;
        assert!(!app.tick(), "nothing shown yet");
        draw_app(&mut app, 80, 24);
        app.clock = at_9_30s;
        assert!(!app.tick(), "same minute");
        app.clock = at_10;
        assert!(app.tick(), "the clock moved on");
        draw_app(&mut app, 80, 24);
        assert!(!app.tick());
        app.mode = crate::config::Mode::Dev;
        app.clock = at_9;
        assert!(!app.tick(), "Dev shows no clock");
    }

    // ---- HDIR-96: favorites and history ----

    fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(5), "{what} timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn hot(paths: Vec<PathBuf>) -> crate::places::Hotlist {
        crate::places::Hotlist::from_entries(
            paths
                .into_iter()
                .map(|p| crate::places::HotEntry::dir(p, None))
                .collect(),
        )
    }

    fn fav_paths(app: &App) -> Vec<PathBuf> {
        app.favorites.places().into_iter().map(|(p, _)| p).collect()
    }

    #[test]
    fn f11_adds_the_current_folder_and_keeps_it_for_the_next_run() {
        let (t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::F(11));
        assert_eq!(menu_items(&app), ["+ 현재 폴더 추가"]);
        press(&mut app, KeyCode::Enter);
        assert!(app.menu.is_none());
        assert_eq!(fav_paths(&app), std::slice::from_ref(&root));
        assert!(
            app.status.as_deref().unwrap().contains("즐겨찾기에 추가"),
            "{:?}",
            app.status
        );
        let file = crate::places::favorites_file(cfg.path());
        wait_for("save", || {
            fs::read_to_string(&file).is_ok_and(|t| t.contains("paths"))
        });
        // adding it again says so
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.len(), 1);
        assert!(
            app.status.as_deref().unwrap().contains("이미"),
            "{:?}",
            app.status
        );
        // a new run reads them back
        let (_t2, mut again) = fixture();
        again.configure(Some(cfg.path().to_path_buf()), None);
        assert_eq!(fav_paths(&again), [root]);
        drop(t);
    }

    #[test]
    fn quick_favorite_changes_end_with_the_latest_list_on_disk() {
        let (t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        let mut dirs = Vec::new();
        for i in 0..20 {
            let d = t.path().join(format!("d{i:02}"));
            fs::create_dir(&d).unwrap();
            dirs.push(crate::platform::canonicalize(&d).unwrap());
        }
        for d in &dirs {
            app.panels[0].cwd = d.clone();
            app.add_favorite();
        }
        for i in (0..20).step_by(2) {
            app.open_favorites(0);
            let at = fav_paths(&app).iter().position(|p| *p == dirs[i]).unwrap();
            app.delete_favorite(1 + at);
        }
        app.menu = None;
        let want = app.favorites.clone();
        assert_eq!(want.len(), 10);
        let file = crate::places::favorites_file(cfg.path());
        let on_disk = || crate::places::load_favorites(Some(cfg.path())).0;
        wait_for("latest list saved", || on_disk() == want);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(on_disk(), want, "an older save never lands last");
        assert!(file.exists());
    }

    #[test]
    fn quitting_right_after_a_change_waits_for_the_save() {
        let (_t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        app.add_favorite();
        assert!(app.flush_favorites(Duration::from_secs(5)));
        assert_eq!(
            crate::places::load_favorites(Some(cfg.path())).0,
            app.favorites,
            "written by the time flush returns"
        );
        assert!(app.flush_favorites(Duration::ZERO), "nothing pending");
    }

    #[test]
    fn a_favorite_takes_the_active_panel_there_and_can_be_deleted() {
        let (t, mut app) = fixture();
        let target = t.path().join("한글 폴더 a");
        fs::create_dir(&target).unwrap();
        let target = crate::platform::canonicalize(&target).unwrap();
        app.favorites = hot(vec![target.clone(), t.path().join("gone")]);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(11));
        let items = menu_items(&app);
        assert_eq!(items.len(), 3, "{items:?}");
        assert!(items[1].contains("한글 폴더 a"), "{items:?}");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.panels[1].cwd, target, "the active (right) panel moved");
        // a missing favorite: a message, the folder stays
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.panels[1].cwd, target);
        assert!(app.panels[1].error.is_some() || app.status.is_some());
        // Delete removes the entry under the cursor and keeps the list open
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Delete);
        assert_eq!(fav_paths(&app), std::slice::from_ref(&target));
        assert_eq!(menu_items(&app).len(), 2);
        // the "add" row cannot be deleted
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Delete);
        assert_eq!(fav_paths(&app), [target]);
    }

    // ---- HDIR-155: the hotlist (labels, order, separators, numbers) ----

    use crate::places::{HotEntry, Hotlist};

    fn labeled(p: &Path, l: &str) -> HotEntry {
        HotEntry::dir(p, Some(l))
    }

    /// An app with a config dir and folders `names` (hard ones: a space,
    /// Korean, an apostrophe) under the panel's folder, all in the list.
    fn hot_app(names: &[&str]) -> (TempDir, TempDir, App, Vec<PathBuf>) {
        let (t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        let root = app.panels[0].cwd.clone();
        let dirs: Vec<PathBuf> = names
            .iter()
            .map(|n| {
                let d = root.join(n);
                fs::create_dir(&d).unwrap();
                d
            })
            .collect();
        app.favorites = hot(dirs.clone());
        (t, cfg, app, dirs)
    }

    /// What is on disk once the saves are done.
    fn saved(app: &App, cfg: &TempDir) -> Hotlist {
        assert!(app.flush_favorites(Duration::from_secs(5)));
        let (l, w) = crate::places::load_favorites(Some(cfg.path()));
        assert!(w.is_empty(), "{w:?}");
        l
    }

    fn shift(app: &mut App, code: KeyCode) {
        press_mods(app, code, KeyModifiers::SHIFT);
    }

    #[test]
    fn the_list_shows_numbers_labels_notes_and_a_rule() {
        let (_t, mut app) = fixture();
        app.favorites = Hotlist::from_entries(vec![
            labeled(Path::new("/srv/web"), "웹 \"서버\""),
            HotEntry::Separator,
            HotEntry::dir("/srv/docs", None),
        ]);
        press(&mut app, KeyCode::F(11));
        let m = &app.menu.as_ref().unwrap().menu;
        assert_eq!(
            m.items,
            ["+ 현재 폴더 추가", "1 웹 \"서버\"", "", "2 /srv/docs"]
        );
        assert_eq!(m.notes[1], "/srv/web", "the label's path, dimmed");
        assert_eq!(m.rules, [false, false, true, false]);
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            app.open_favorites(1);
            let text = draw_text(&mut app, 60, 14);
            for want in [
                " Favorites ",
                "│ + Add current folder",
                "│ 1 웹 \"서버\"  /srv/web",
                "│──────",
                "│ 2 /srv/docs",
            ] {
                assert!(text.contains(want), "{want}\n{text}");
            }
            let rows: Vec<&str> = text.lines().collect();
            let top = rows.iter().position(|r| r.contains("Favorites")).unwrap();
            let box_rows: Vec<String> = rows[top..top + 6]
                .iter()
                .map(|r| {
                    let from = r.find(['┌', '│', '└']).unwrap();
                    let rest = &r[from..];
                    let skip = rest.chars().next().unwrap().len_utf8();
                    let end = rest[skip..].find(['┐', '│', '┘']).unwrap() + skip;
                    rest[..end + 3].to_string()
                })
                .collect();
            assert_eq!(
                box_rows,
                [
                    "┌ Favorites ─────────────────┐",
                    "│ + Add current folder       │",
                    "│ 1 웹 \"서버\"  /srv/web      │",
                    "│────────────────────────────│",
                    "│ 2 /srv/docs                │",
                    "└────────────────────────────┘",
                ]
            );
        });
    }

    #[test]
    fn only_the_first_nine_folders_get_numbers() {
        let (_t, mut app) = fixture();
        let mut l = Vec::new();
        for i in 0..11 {
            l.push(HotEntry::dir(format!("/d{i}"), None));
            if i == 3 {
                l.push(HotEntry::Separator);
            }
        }
        app.favorites = Hotlist::from_entries(l);
        press(&mut app, KeyCode::F(11));
        let items = menu_items(&app);
        assert_eq!(items[4], "4 /d3");
        assert_eq!(items[5], "", "the separator has no number");
        assert_eq!(items[6], "5 /d4");
        assert_eq!(items[10], "9 /d8");
        assert_eq!(items[11], "  /d9", "no digit past nine");
    }

    #[test]
    fn f2_and_r_label_a_folder_and_an_empty_label_clears_it() {
        let (_t, cfg, mut app, dirs) = hot_app(&["한글 폴더", "it's b"]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(2));
        assert!(app.menu.is_none());
        assert!(matches!(
            &app.dialog,
            Some((Dialog::Input { value, .. }, PendingAction::FavoriteLabel { .. })) if value.is_empty()
        ));
        type_str(&mut app, "내 \"작업\"");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.entries()[0], labeled(&dirs[0], "내 \"작업\""));
        let m = &app.menu.as_ref().unwrap().menu;
        assert_eq!(m.items[1], "1 내 \"작업\"", "the list is back");
        assert_eq!(m.cursor, 1, "on the same row");
        assert_eq!(saved(&app, &cfg), app.favorites);
        // `r` on the second one, then clear the first with an empty answer
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('r'));
        type_str(&mut app, "b");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.entries()[1].label(), Some("b"));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Char('r'));
        let Some((Dialog::Input { value, .. }, _)) = &app.dialog else {
            panic!("{:?}", app.dialog);
        };
        assert_eq!(value, "내 \"작업\"", "starts from the label");
        for _ in 0..value.chars().count() {
            press(&mut app, KeyCode::Backspace);
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.entries()[0], HotEntry::dir(&dirs[0], None));
        assert!(menu_items(&app)[1].contains("한글 폴더"), "the path again");
        assert_eq!(saved(&app, &cfg), app.favorites);
        // Esc leaves the label alone
        press(&mut app, KeyCode::F(2));
        type_str(&mut app, "x");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.favorites.entries()[0], HotEntry::dir(&dirs[0], None));
    }

    #[test]
    fn labels_are_not_asked_for_on_the_add_row_or_a_separator() {
        let (_t, _cfg, mut app, _d) = hot_app(&["a"]);
        app.favorites = Hotlist::from_entries(vec![HotEntry::Separator]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::F(2));
        assert!(app.dialog.is_none() && app.menu.is_some(), "add row");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('r'));
        assert!(app.dialog.is_none() && app.menu.is_some(), "separator");
    }

    #[test]
    fn shift_and_alt_arrows_move_an_entry_and_the_order_is_saved() {
        let (_t, cfg, mut app, dirs) = hot_app(&["a", "b", "c"]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        // the first one cannot go up
        shift(&mut app, KeyCode::Up);
        assert_eq!(fav_paths(&app), dirs);
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1);
        shift(&mut app, KeyCode::Down);
        assert_eq!(
            fav_paths(&app),
            [dirs[1].clone(), dirs[0].clone(), dirs[2].clone()]
        );
        assert_eq!(
            app.menu.as_ref().unwrap().menu.cursor,
            2,
            "the cursor follows"
        );
        press_mods(&mut app, KeyCode::Down, KeyModifiers::ALT);
        assert_eq!(
            fav_paths(&app),
            [dirs[1].clone(), dirs[2].clone(), dirs[0].clone()]
        );
        // the last one cannot go down
        shift(&mut app, KeyCode::Down);
        assert_eq!(
            fav_paths(&app),
            [dirs[1].clone(), dirs[2].clone(), dirs[0].clone()]
        );
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 3);
        press_mods(&mut app, KeyCode::Up, KeyModifiers::ALT);
        assert_eq!(
            fav_paths(&app),
            [dirs[1].clone(), dirs[0].clone(), dirs[2].clone()]
        );
        assert_eq!(saved(&app, &cfg), app.favorites, "the order is on disk");
        // on the add row nothing moves
        press(&mut app, KeyCode::Home);
        shift(&mut app, KeyCode::Down);
        assert_eq!(
            fav_paths(&app),
            [dirs[1].clone(), dirs[0].clone(), dirs[2].clone()]
        );
    }

    #[test]
    fn a_separator_goes_below_the_cursor_and_delete_removes_it() {
        let (_t, cfg, mut app, dirs) = hot_app(&["a", "b"]);
        press(&mut app, KeyCode::F(11));
        // not on the add row
        press(&mut app, KeyCode::Char('-'));
        assert_eq!(app.favorites.len(), 2);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('-'));
        assert_eq!(app.favorites.entries()[1], HotEntry::Separator);
        let m = &app.menu.as_ref().unwrap().menu;
        assert_eq!(
            (m.cursor, m.rules.clone()),
            (2, vec![false, false, true, false])
        );
        assert_eq!(saved(&app, &cfg), app.favorites);
        // `-` again below a separator does nothing
        press(&mut app, KeyCode::Char('-'));
        assert_eq!(app.favorites.len(), 3);
        // Enter on it neither closes the list nor moves a panel
        let here = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Enter);
        assert!(app.menu.is_some(), "still open");
        assert_eq!(app.panels[0].cwd, here);
        // the numbers skip it: b is 2
        assert_eq!(
            menu_items(&app)[3],
            format!("2 {}", ui::tilde_path(&dirs[1]))
        );
        press(&mut app, KeyCode::Delete);
        assert_eq!(fav_paths(&app), dirs);
        assert_eq!(app.favorites.len(), 2, "the separator is gone");
        assert!(app.menu.is_some());
        assert_eq!(saved(&app, &cfg), app.favorites);
    }

    #[test]
    fn a_digit_in_the_list_goes_straight_to_that_folder() {
        let (_t, _cfg, mut app, dirs) = hot_app(&["a b", "한글", "it's"]);
        app.favorites = Hotlist::from_entries(vec![
            HotEntry::dir(&dirs[0], None),
            HotEntry::Separator,
            labeled(&dirs[1], "둘"),
            HotEntry::dir(&dirs[2], None),
        ]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('9'));
        assert!(app.menu.is_some(), "no ninth: the list stays");
        press(&mut app, KeyCode::Char('3'));
        settle(&mut app);
        assert!(app.menu.is_none());
        assert_eq!(app.panels[0].cwd, dirs[2], "3 skips the separator");
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('2'));
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, dirs[1]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('1'));
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, dirs[0]);
    }

    #[test]
    fn a_folder_that_is_gone_is_reported_not_fatal() {
        let (_t, _cfg, mut app, dirs) = hot_app(&["a", "b"]);
        let here = app.panels[0].cwd.clone();
        fs::remove_dir(&dirs[0]).unwrap();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('1'));
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, here);
        assert!(app.panels[0].error.is_some() || app.status.is_some());
        // the entry stays: it may be a drive that is not mounted right now
        assert_eq!(app.favorites.len(), 2);
    }

    #[test]
    fn a_and_shift_enter_add_the_current_folder_under_a_label() {
        let (_t, cfg, mut app) = {
            let (t, mut app) = fixture();
            let cfg = tempfile::tempdir().unwrap();
            app.configure(Some(cfg.path().to_path_buf()), None);
            (t, cfg, app)
        };
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('a'));
        assert!(app.menu.is_none());
        assert!(matches!(
            &app.dialog,
            Some((Dialog::Input { .. }, PendingAction::FavoriteAdd { path, .. })) if *path == root
        ));
        assert!(
            app.favorites.is_empty(),
            "nothing is added before the answer"
        );
        type_str(&mut app, "프로젝트 루트");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.entries(), [labeled(&root, "프로젝트 루트")]);
        assert!(app.status.as_deref().unwrap().contains("즐겨찾기에 추가"));
        assert_eq!(saved(&app, &cfg), app.favorites);
        // already there: said before any question
        press(&mut app, KeyCode::F(11));
        shift(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        assert!(
            app.status.as_deref().unwrap().contains("이미"),
            "{:?}",
            app.status
        );
        assert_eq!(app.favorites.len(), 1);
        // an empty answer adds it without a label
        app.favorites = Hotlist::default();
        press(&mut app, KeyCode::F(11));
        shift(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_some(), "Shift+Enter asks too");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.entries(), [HotEntry::dir(&root, None)]);
        // Esc adds nothing
        app.favorites = Hotlist::default();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Esc);
        assert!(app.favorites.is_empty() && app.dialog.is_none());
    }

    #[test]
    fn a_remote_folder_is_refused_before_the_label_is_asked() {
        let (_t, mut app) = fixture();
        let sess =
            crate::testutil::session(crate::testutil::FakeCmd::new(|_| crate::testutil::ok("")));
        app.panels[0].location = Location::Remote(sess);
        app.panels[0].cwd = PathBuf::from("/srv");
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog.is_none() && app.menu.is_none());
        assert!(
            app.status.as_deref().unwrap().contains("원격"),
            "{:?}",
            app.status
        );
        assert!(app.favorites.is_empty());
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Enter);
        assert!(app.favorites.is_empty(), "the plain add is refused too");
    }

    #[test]
    fn an_archive_panel_does_not_use_the_hotlist() {
        for a in [Action::Favorites, Action::Hotlist1, Action::Hotlist9] {
            assert_eq!(
                archive_block(a, true, false),
                Some(ArchiveBlock::Unsupported),
                "{a:?}"
            );
        }
    }

    #[test]
    fn bound_keys_go_to_a_numbered_favorite_from_the_panel() {
        let (_t, mut app) = configured(
            "[keys.bind]\nhotlist1 = [\"Ctrl+1\"]\nhotlist2 = [\"Alt+@\"]\n",
            None,
        );
        let root = app.panels[0].cwd.clone();
        let dirs: Vec<PathBuf> = ["a b", "한글"]
            .iter()
            .map(|n| {
                let d = root.join(n);
                fs::create_dir(&d).unwrap();
                d
            })
            .collect();
        app.favorites = Hotlist::from_entries(vec![
            HotEntry::Separator,
            HotEntry::dir(&dirs[0], None),
            HotEntry::dir(&dirs[1], None),
        ]);
        press_mods(&mut app, KeyCode::Char('@'), KeyModifiers::ALT);
        settle(&mut app);
        assert!(app.menu.is_none(), "the list never opened");
        assert_eq!(app.panels[0].cwd, dirs[1]);
        press_mods(&mut app, KeyCode::Char('1'), KeyModifiers::CONTROL);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, dirs[0]);
        // an unbound number: the reason, and the panel stays
        let mut keys = crate::keymap::KeysConfig::default();
        keys.bind.insert(
            "hotlist7".into(),
            crate::keymap::StringOrVec::One("Alt+&".into()),
        );
        app.settings.keymap = crate::keymap::build(&keys).0;
        press_mods(&mut app, KeyCode::Char('&'), KeyModifiers::ALT);
        assert!(
            app.status.as_deref().unwrap().contains('7'),
            "{:?}",
            app.status
        );
        assert_eq!(app.panels[0].cwd, dirs[0]);
        // by default nothing is bound: plain and Ctrl digits are not jumps
        app.settings.keymap = crate::keymap::Keymap::preset("mdir").unwrap();
        app.status = None;
        press_mods(&mut app, KeyCode::Char('2'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.panels[0].cwd, dirs[0]);
        assert_eq!(app.status, None);
    }

    #[test]
    fn an_old_favorites_file_loads_and_is_rewritten_in_the_new_form() {
        let (_t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        fs::write(
            crate::places::favorites_file(cfg.path()),
            "# hdir favorites (F11)\npaths = [\n  \"/srv/a b\",\n  \"/홈/c\",\n]\n",
        )
        .unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        assert_eq!(app.settings.warnings, Vec::<String>::new());
        assert_eq!(
            fav_paths(&app),
            [PathBuf::from("/srv/a b"), PathBuf::from("/홈/c")]
        );
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(2));
        type_str(&mut app, "A");
        press(&mut app, KeyCode::Enter);
        let back = saved(&app, &cfg);
        assert_eq!(back.entries()[0].label(), Some("A"));
        assert_eq!(back.entries()[1], HotEntry::dir("/홈/c", None));
    }

    #[test]
    fn the_tree_shows_the_labels_of_favorites() {
        let (t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        app.favorites = Hotlist::from_entries(vec![
            labeled(&root.join("bdir"), "비 폴더"),
            HotEntry::Separator,
            HotEntry::dir(root.join("adir"), None),
        ]);
        tree_inside(&mut app, t.path());
        alt_f10(&mut app);
        settle_tree(&mut app);
        let rows = app.tree.as_ref().unwrap().rows();
        let places: Vec<&crate::tree::Row> = rows
            .iter()
            .filter(|r| r.kind == crate::tree::RowKind::Place)
            .collect();
        assert_eq!(places[0].path, root.join("bdir"));
        assert!(
            places[0].name.starts_with("비 폴더  "),
            "{:?}",
            places[0].name
        );
        assert_eq!(places[1].name, ui::tilde_path(&root.join("adir")));
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("비 폴더"), "{text}");
        // Enter on the labeled one goes there
        press(&mut app, KeyCode::Home);
        for _ in 0..places.len() + 2 {
            press(&mut app, KeyCode::Up);
        }
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("bdir"));
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("bdir"));
    }

    #[test]
    fn a_and_shift_enter_work_from_any_row_and_esc_returns_to_the_list() {
        let (_t, _cfg, mut app, dirs) = hot_app(&["a", "b"]);
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('a'));
        assert!(matches!(
            &app.dialog,
            Some((_, PendingAction::FavoriteAdd { path, .. })) if *path == root
        ));
        // Esc: the list is back, the cursor on the same row, nothing added
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none());
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 2);
        assert_eq!(app.favorites.len(), 2);
        shift(&mut app, KeyCode::Enter);
        type_str(&mut app, "루트");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.len(), 3);
        assert_eq!(app.favorites.entries()[2], labeled(&root, "루트"));
        assert_eq!(fav_paths(&app)[..2], dirs[..]);
    }

    #[test]
    fn esc_in_the_label_dialog_returns_to_the_list_where_it_was() {
        let (_t, _cfg, mut app, _d) = hot_app(&["a", "b"]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(2));
        type_str(&mut app, "x");
        press(&mut app, KeyCode::Esc);
        assert!(app.dialog.is_none());
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 2);
        assert_eq!(app.favorites.entries()[1].label(), None);
    }

    #[test]
    fn deleting_the_folder_between_separators_leaves_one_separator() {
        let (_t, _cfg, mut app, _d) = hot_app(&["a", "b", "c"]);
        let e = app.favorites.entries().to_vec();
        app.favorites = Hotlist::from_entries(vec![
            e[0].clone(),
            HotEntry::Separator,
            e[1].clone(),
            HotEntry::Separator,
            e[2].clone(),
        ]);
        press(&mut app, KeyCode::F(11));
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Delete);
        assert_eq!(
            app.menu.as_ref().unwrap().menu.rules,
            [false, false, true, false]
        );
        assert_eq!(app.favorites.len(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_with_a_non_utf8_name_is_refused_and_never_blocks_saves() {
        use std::os::unix::ffi::OsStrExt;
        let (_t, cfg, mut app, dirs) = hot_app(&["ok"]);
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/srv/x\xff"));
        app.panels[0].cwd = bad.clone();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.len(), 1, "refused");
        assert!(
            app.status.is_some() && app.dialog.is_none(),
            "{:?}",
            app.status
        );
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog.is_none(), "no label is asked for it either");
        assert_eq!(app.favorites.len(), 1);
        // a list that somehow holds one: the others are still saved, and said
        app.favorites.add(&bad, None);
        app.save_favorites();
        assert!(app.flush_favorites(Duration::from_secs(5)));
        let (back, w) = crate::places::load_favorites(Some(cfg.path()));
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            back.places()
                .into_iter()
                .map(|(p, _)| p)
                .collect::<Vec<_>>(),
            dirs
        );
        app.tick();
        assert!(
            app.status.as_deref().is_some_and(|s| s.contains("UTF-8")),
            "{:?}",
            app.status
        );
    }

    #[test]
    fn a_broken_favorites_file_is_kept_aside_before_it_is_overwritten() {
        let (_t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        let broken = "paths = [\"/srv/내 폴더\",\n# hand edit gone wrong\n";
        fs::write(crate::places::favorites_file(cfg.path()), broken).unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        assert!(app.favorites.is_empty());
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Enter);
        assert!(app.flush_favorites(Duration::from_secs(5)));
        let bak = cfg.path().join("favorites.toml.bak");
        assert_eq!(
            fs::read_to_string(&bak).unwrap(),
            broken,
            "the bytes survive"
        );
        assert_eq!(
            crate::places::load_favorites(Some(cfg.path())).0.places(),
            [(root, None)],
            "the new file holds the new list"
        );
        app.tick();
        assert!(
            app.status
                .as_deref()
                .is_some_and(|s| s.contains("favorites.toml.bak")),
            "{:?}",
            app.status
        );
        // only the first save keeps a copy
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('-'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('r'));
        type_str(&mut app, "x");
        press(&mut app, KeyCode::Enter);
        assert!(app.flush_favorites(Duration::from_secs(5)));
        assert!(!cfg.path().join("favorites.toml.bak.1").exists());
        assert_eq!(fs::read_to_string(&bak).unwrap(), broken);
    }

    #[test]
    fn adding_with_a_label_returns_to_the_list_on_the_new_entry() {
        let (_t, _cfg, mut app, _d) = hot_app(&["a", "b"]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('a'));
        type_str(&mut app, "새");
        press(&mut app, KeyCode::Enter);
        let m = &app.menu.as_ref().expect("the list is open again").menu;
        assert_eq!(m.cursor, 3, "on the new entry");
        assert!(m.items[3].contains('새'));
        assert!(app.status.as_deref().unwrap().contains("즐겨찾기에 추가"));
        // "already there" leaves nothing to show: the list stays closed
        press(&mut app, KeyCode::Char('a'));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn the_readme_describes_the_hotlist() {
        let readme = include_str!("../README.md");
        for want in [
            "hotlist1",
            "F2",
            "Shift+↑",
            "구분선",
            "[[entries]]",
            "favorites.toml",
        ] {
            assert!(readme.contains(want), "README lacks {want}");
        }
    }

    // ---- HDIR-161: left + right folder pairs in the hotlist ----

    /// An app (with a config dir) whose left panel shows `a dir` and the
    /// right panel `한글 dir`, both new folders under the start folder.
    fn pair_app() -> (TempDir, TempDir, App, PathBuf, PathBuf) {
        let (t, mut app) = fixture();
        let cfg = tempfile::tempdir().unwrap();
        app.configure(Some(cfg.path().to_path_buf()), None);
        let root = app.panels[0].cwd.clone();
        let (l, r) = (root.join("a dir"), root.join("한글 it's"));
        fs::create_dir(&l).unwrap();
        fs::create_dir(&r).unwrap();
        app.go_local_dir(0, l.clone());
        app.go_local_dir(1, r.clone());
        settle(&mut app);
        (t, cfg, app, l, r)
    }

    /// Tick until the pair check and the loads it started are over.
    fn settle_pair(app: &mut App) {
        let start = Instant::now();
        while app.pair_wanted.is_some() || app.panels.iter().any(|p| p.loading.is_some()) {
            assert!(start.elapsed() < Duration::from_secs(5), "pair timed out");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        app.tick();
    }

    #[test]
    fn p_in_the_list_adds_the_current_pair_and_saves_it() {
        let (_t, cfg, mut app, l, r) = pair_app();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(app.favorites.entries(), [HotEntry::pair(&l, &r, None)]);
        assert!(
            app.status.as_deref().unwrap().contains("추가"),
            "{:?}",
            app.status
        );
        assert_eq!(saved(&app, &cfg), app.favorites);
        // the same pair twice: said, not added
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('p'));
        assert!(app.status.as_deref().unwrap().contains("이미"));
        assert_eq!(app.favorites.len(), 1);
        // the plain add is another thing: a pair does not block the folder
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.len(), 2);
        // swapped sides are another pair (the sides are left and right, not
        // active and other)
        app.go_local_dir(0, r.clone());
        app.go_local_dir(1, l.clone());
        settle(&mut app);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('p'));
        assert_eq!(app.favorites.len(), 3);
    }

    #[test]
    fn shift_p_asks_for_a_label_first() {
        let (_t, cfg, mut app, l, r) = pair_app();
        press(&mut app, KeyCode::F(11));
        shift(&mut app, KeyCode::Char('P'));
        assert!(app.menu.is_none());
        assert!(matches!(
            &app.dialog,
            Some((Dialog::Input { .. }, PendingAction::FavoritePairAdd { left, right, .. }))
                if *left == l && *right == r
        ));
        assert!(app.favorites.is_empty(), "nothing before the answer");
        type_str(&mut app, "웹 \"작업\"");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.favorites.entries(),
            [HotEntry::pair(&l, &r, Some("웹 \"작업\""))]
        );
        assert!(app.menu.is_some(), "back on the list");
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 1, "on the new row");
        assert_eq!(saved(&app, &cfg), app.favorites);
        // the pair is there now: said before any question
        press(&mut app, KeyCode::Char('P'));
        assert!(app.dialog.is_none(), "already there: said before asking");
        assert!(app.status.as_deref().unwrap().contains("이미"));
    }

    #[test]
    fn a_pair_is_refused_when_a_side_is_not_a_plain_local_folder() {
        let (_t, _cfg, mut app, _l, _r) = pair_app();
        app.trash_views[1] = Some(TrashView::new(app.panels[1].cwd.clone()));
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('p'));
        assert!(app.favorites.is_empty());
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .contains("아직 지원하지 않음"),
            "{:?}",
            app.status
        );
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('P'));
        assert!(app.dialog.is_none() && app.favorites.is_empty());
    }

    #[test]
    fn the_list_tells_pairs_from_folders() {
        let (_t, mut app) = fixture();
        app.favorites = Hotlist::from_entries(vec![
            HotEntry::dir("/srv/web", None),
            HotEntry::pair("/srv/a", "/srv/b", None),
            HotEntry::pair("/srv/c", "/srv/d", Some("작업\n쌍")),
        ]);
        press(&mut app, KeyCode::F(11));
        let m = &app.menu.as_ref().unwrap().menu;
        assert_eq!(m.items[1], "1 /srv/web");
        assert_eq!(m.items[2], "2 /srv/a ⇄ /srv/b");
        assert_eq!(m.items[3], "3 ⇄ 작업 쌍");
        assert_eq!(m.notes[3], "/srv/c ⇄ /srv/d");
        // long sides are cut at the front so that both stay visible
        let long = format!("/very/long/{}/left", "x".repeat(80));
        app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&long, "/r/ight\n", None)]);
        app.open_favorites(0);
        let item = &app.menu.as_ref().unwrap().menu.items[1];
        assert!(
            item.contains("…") && item.contains("left ⇄ /r/ight "),
            "{item}"
        );
        assert!(!item.contains('\n'));
        assert!(
            unicode_width::UnicodeWidthStr::width(item.as_str()) < 80,
            "{item}"
        );
    }

    #[test]
    fn the_list_with_a_pair_looks_like_this() {
        let (_t, mut app) = fixture();
        app.favorites = Hotlist::from_entries(vec![
            HotEntry::dir("/srv/web", None),
            HotEntry::pair("/srv/a", "/srv/b", None),
            HotEntry::pair("/srv/c", "/srv/d", Some("작업")),
        ]);
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            app.open_favorites(2);
            let text = draw_text(&mut app, 60, 14);
            for want in [
                "│ + Add current folder",
                "│ 1 /srv/web",
                "│ 2 /srv/a ⇄ /srv/b",
                "│ 3 ⇄ 작업  /srv/c ⇄ /srv/d",
            ] {
                assert!(text.contains(want), "{want}\n{text}");
            }
        });
    }

    #[test]
    fn choosing_a_pair_moves_both_panels_and_keeps_the_active_side() {
        let (_t, _cfg, mut app, l, r) = pair_app();
        let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
        app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
        // both panels somewhere else, the right one active
        app.go_local_dir(0, root.clone());
        app.go_local_dir(1, root.join("adir"));
        settle(&mut app);
        app.active = 1;
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.menu.is_none());
        settle_pair(&mut app);
        assert_eq!(
            (app.panels[0].cwd.clone(), app.panels[1].cwd.clone()),
            (l.clone(), r.clone())
        );
        assert_eq!(app.active, 1, "the active side stays");
        // both visits are in the history
        press(&mut app, KeyCode::F(12));
        let items = menu_items(&app);
        assert!(
            items.iter().any(|i| i.ends_with("a dir"))
                && items.iter().any(|i| i.ends_with("한글 it's")),
            "{items:?}"
        );
    }

    #[test]
    fn a_pair_has_a_quick_number_and_a_hotlist_key() {
        let (_t, _cfg, mut app, l, r) = pair_app();
        let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
        app.favorites = Hotlist::from_entries(vec![
            HotEntry::dir(root.join("adir"), None),
            HotEntry::Separator,
            HotEntry::pair(&l, &r, None),
        ]);
        let start = |app: &mut App| {
            app.go_local_dir(0, root.clone());
            app.go_local_dir(1, root.clone());
            settle(app);
        };
        start(&mut app);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('2'));
        settle_pair(&mut app);
        assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
        start(&mut app);
        app.panel_action(Action::Hotlist2);
        settle_pair(&mut app);
        assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
    }

    #[test]
    fn a_pair_with_a_missing_folder_moves_neither_panel() {
        for gone_left in [true, false] {
            let (_t, _cfg, mut app, l, r) = pair_app();
            let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
            app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
            app.go_local_dir(0, root.clone());
            app.go_local_dir(1, root.join("bdir"));
            settle(&mut app);
            fs::remove_dir(if gone_left { &l } else { &r }).unwrap();
            press(&mut app, KeyCode::F(11));
            press(&mut app, KeyCode::Char('1'));
            settle_pair(&mut app);
            assert_eq!(app.panels[0].cwd, root, "left stays");
            assert_eq!(app.panels[1].cwd, root.join("bdir"), "right stays");
            let said = app.status.clone().unwrap();
            assert!(said.contains("열 수 없음"), "{said}");
            let shown = ui::tilde_path(if gone_left { &l } else { &r });
            assert!(said.contains(&shown), "names the folder: {said}");
            assert_eq!(app.favorites.len(), 1, "the entry stays");
        }
    }

    #[test]
    fn the_pair_check_runs_off_the_ui_thread_and_only_the_latest_counts() {
        let (_t, _cfg, mut app, l, r) = pair_app();
        let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
        app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
        app.go_local_dir(0, root.clone());
        app.go_local_dir(1, root.clone());
        settle(&mut app);
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let g = Arc::clone(&gate);
        app.place_check = Arc::new(move |_| {
            let open = g.0.lock().unwrap();
            drop(g.1.wait_timeout_while(open, Duration::from_secs(10), |o| !*o));
            true
        });
        app.go_to_entry(app.favorites.entries()[0].clone());
        assert_eq!(app.panels[0].cwd, root, "not decided on the UI thread");
        assert!(app.pair_wanted.is_some());
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        settle_pair(&mut app);
        assert_eq!(app.panels[0].cwd, l);
        assert_eq!(app.panels[1].cwd, r);
    }

    #[test]
    fn labels_move_and_delete_work_on_pairs_too() {
        let (_t, cfg, mut app, l, r) = pair_app();
        app.favorites = Hotlist::from_entries(vec![
            HotEntry::dir(&l, None),
            HotEntry::pair(&l, &r, None),
            HotEntry::pair(&r, &l, Some("뒤집음")),
        ]);
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(2));
        assert!(matches!(
            &app.dialog,
            Some((Dialog::Input { .. }, PendingAction::FavoriteLabel { .. }))
        ));
        type_str(&mut app, "쌍");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.favorites.entries()[1].label(), Some("쌍"));
        assert_eq!(
            app.favorites.entries()[2],
            HotEntry::pair(&r, &l, Some("뒤집음")),
            "the other pair is not touched"
        );
        assert_eq!(app.menu.as_ref().unwrap().menu.cursor, 2);
        shift(&mut app, KeyCode::Up);
        assert_eq!(
            app.favorites.entries()[0].pair_paths(),
            Some((l.as_path(), r.as_path()))
        );
        press(&mut app, KeyCode::Char('-'));
        assert!(app.favorites.entries()[1].is_separator());
        assert_eq!(saved(&app, &cfg), app.favorites);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Delete);
        assert!(
            app.favorites
                .entries()
                .iter()
                .all(|e| e.pair_paths() != Some((l.as_path(), r.as_path())))
        );
        assert!(app.status.as_deref().unwrap().contains("지움"));
        assert_eq!(saved(&app, &cfg), app.favorites);
    }

    #[test]
    fn the_tree_leaves_pairs_out() {
        let (t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        app.favorites = Hotlist::from_entries(vec![
            HotEntry::pair(root.join("adir"), root.join("bdir"), None),
            HotEntry::dir(root.join("adir"), None),
        ]);
        tree_inside(&mut app, t.path());
        alt_f10(&mut app);
        settle_tree(&mut app);
        let n = app
            .tree
            .as_ref()
            .unwrap()
            .rows()
            .iter()
            .filter(|r| r.kind == crate::tree::RowKind::Place && r.path == root.join("adir"))
            .count();
        assert_eq!(n, 1, "the folder, not the pair");
    }

    #[test]
    fn the_readme_describes_pairs() {
        let readme = include_str!("../README.md");
        for want in ["left = ", "right = ", "add_pair", "add_pair_labeled", "⇄"] {
            assert!(readme.contains(want), "README lacks {want}");
        }
    }

    // ---- HDIR-161 review fixes ----

    /// Make the folder checks wait until the returned opener is called;
    /// the counter says how many checks have started.
    fn hold_checks(app: &mut App) -> (impl Fn() + use<>, Arc<std::sync::atomic::AtomicUsize>) {
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (g, s) = (Arc::clone(&gate), Arc::clone(&started));
        app.place_check = Arc::new(move |_| {
            s.fetch_add(1, Ordering::SeqCst);
            let open = g.0.lock().unwrap();
            drop(g.1.wait_timeout_while(open, Duration::from_secs(10), |o| !*o));
            true
        });
        let open = move || {
            *gate.0.lock().unwrap() = true;
            gate.1.notify_all();
        };
        (open, started)
    }

    /// Both panels in the start folder, `pair_app`'s pair in the list.
    fn pair_ready() -> (TempDir, App, PathBuf, PathBuf, PathBuf) {
        let (t, cfg, mut app, l, r) = pair_app();
        let root = app.panels[0].cwd.parent().unwrap().to_path_buf();
        app.favorites = Hotlist::from_entries(vec![HotEntry::pair(&l, &r, None)]);
        app.go_local_dir(0, root.clone());
        app.go_local_dir(1, root.clone());
        settle(&mut app);
        drop(cfg);
        (t, app, root, l, r)
    }

    #[test]
    fn a_pair_is_dropped_when_a_panel_moved_while_it_was_checked() {
        let (_t, mut app, root, _l, _r) = pair_ready();
        let (open, _) = hold_checks(&mut app);
        app.go_to_entry(app.favorites.entries()[0].clone());
        assert!(app.pair_wanted.is_some());
        app.go_local_dir(1, root.join("bdir"));
        settle(&mut app);
        open();
        let start = Instant::now();
        while app.pair_wanted.is_some() {
            assert!(start.elapsed() < Duration::from_secs(5));
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root, "left did not move");
        assert_eq!(app.panels[1].cwd, root.join("bdir"));
    }

    #[test]
    fn choosing_a_folder_cancels_a_pending_pair_and_a_pair_cancels_a_pending_folder() {
        let (_t, mut app, root, _l, _r) = pair_ready();
        let (open, _) = hold_checks(&mut app);
        app.go_to_entry(app.favorites.entries()[0].clone());
        app.go_to_place(root.join("adir"));
        assert!(app.pair_wanted.is_none(), "the later choice wins");
        settle(&mut app);
        open();
        for _ in 0..30 {
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("adir"));
        assert_eq!(app.panels[1].cwd, root, "the pair never landed");
        // and the other way round
        app.place_wanted = Some(PlaceChoice {
            panel: 0,
            generation: app.connect_gen,
            from: (app.panels[0].cwd.clone(), None),
            dir: root.clone(),
        });
        app.go_to_entry(app.favorites.entries()[0].clone());
        assert!(app.place_wanted.is_none());
    }

    #[test]
    fn only_a_queued_pair_says_it_waits() {
        let (_t, mut app, _root, _l, _r) = pair_ready();
        let (open, started) = hold_checks(&mut app);
        app.go_to_entry(app.favorites.entries()[0].clone());
        assert_ne!(app.status.as_deref(), Some(place_wait_msg()), "started");
        for _ in 1..PLACE_CHECKS {
            app.go_to_entry(app.favorites.entries()[0].clone());
        }
        wait_for("checks start", || {
            started.load(Ordering::SeqCst) >= PLACE_CHECKS
        });
        assert_ne!(app.status.as_deref(), Some(place_wait_msg()));
        // every slot taken: this one queues
        app.go_to_entry(app.favorites.entries()[0].clone());
        assert_eq!(app.status.as_deref(), Some(place_wait_msg()));
        // a late answer for a folder choice that was dropped says nothing
        app.place_tx.send((PathBuf::from("/gone"), true)).unwrap();
        app.tick();
        assert_eq!(app.status.as_deref(), Some(place_wait_msg()));
        open();
        settle_pair(&mut app);
        assert_ne!(app.status.as_deref(), Some(place_wait_msg()));
    }

    #[test]
    fn a_panicking_pair_check_still_answers_and_frees_its_slot() {
        let (_t, mut app, root, _l, _r) = pair_ready();
        app.place_check = Arc::new(|_| panic!("check blew up"));
        app.go_to_entry(app.favorites.entries()[0].clone());
        settle_pair(&mut app);
        assert_eq!(app.pair_running, 0);
        assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&root, &root));
        assert!(app.status.as_deref().unwrap().contains("열 수 없음"));
    }

    #[test]
    fn a_trash_view_opened_while_the_pair_was_checked_drops_it() {
        let (_t, mut app, root, _l, _r) = pair_ready();
        let (open, _) = hold_checks(&mut app);
        app.go_to_entry(app.favorites.entries()[0].clone());
        app.trash_views[0] = Some(TrashView::new(root.clone()));
        open();
        let start = Instant::now();
        while app.pair_wanted.is_some() {
            assert!(start.elapsed() < Duration::from_secs(5));
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        settle(&mut app);
        assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&root, &root));
    }

    #[test]
    fn pair_checks_never_pile_up_threads() {
        let (_t, mut app, _root, l, r) = pair_ready();
        let (open, started) = hold_checks(&mut app);
        for _ in 0..PLACE_CHECKS + 3 {
            app.go_to_entry(app.favorites.entries()[0].clone());
        }
        wait_for("checks start", || {
            started.load(Ordering::SeqCst) >= PLACE_CHECKS
        });
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(started.load(Ordering::SeqCst), PLACE_CHECKS, "capped");
        open();
        settle_pair(&mut app);
        assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
    }

    #[test]
    fn a_pair_with_both_folders_missing_names_both() {
        let (_t, mut app, _root, l, r) = pair_ready();
        fs::remove_dir(&l).unwrap();
        fs::remove_dir(&r).unwrap();
        app.go_to_entry(app.favorites.entries()[0].clone());
        settle_pair(&mut app);
        let said = app.status.clone().unwrap();
        for p in [&l, &r] {
            assert!(said.contains(&ui::tilde_path(p)), "{said}");
        }
    }

    #[test]
    fn a_pair_replaces_an_archive_panel_like_a_normal_jump() {
        let (_t, mut app, root, l, r) = pair_ready();
        let zip = root.join("z.zip");
        archive_app::make_zip(&zip);
        app.go_local_dir(0, root.clone());
        settle(&mut app);
        cursor_to(&mut app, "z.zip");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert!(app.panels[0].location.is_archive());
        app.active = 1;
        app.go_to_entry(app.favorites.entries()[0].clone());
        settle_pair(&mut app);
        assert!(!app.panels[0].location.is_archive());
        assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
    }

    #[test]
    fn an_add_that_finds_the_pair_already_there_returns_to_the_list() {
        let (_t, _cfg, mut app, l, r) = pair_app();
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('P'));
        assert!(app.dialog.is_some());
        app.favorites.add_pair(&l, &r, None);
        type_str(&mut app, "x");
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        assert!(app.menu.is_some(), "the list is back");
        assert!(app.status.as_deref().unwrap().contains("이미"));
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_pair_path_is_shown_on_one_line_when_refused() {
        use std::os::unix::ffi::OsStrExt;
        let (_t, _cfg, mut app, _l, _r) = pair_app();
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/x\n\xff"));
        app.panels[1].cwd = bad;
        press(&mut app, KeyCode::F(11));
        press(&mut app, KeyCode::Char('p'));
        let said = app.status.clone().unwrap();
        assert!(said.contains("UTF-8") && !said.contains('\n'), "{said:?}");
        assert!(app.favorites.is_empty());
    }

    #[test]
    fn f12_lists_visited_folders_newest_first_and_goes_back() {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::F(12));
        assert_eq!(menu_items(&app).len(), 1, "only the starting folder");
        press(&mut app, KeyCode::Esc);
        cursor_to(&mut app, "adir");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        press(&mut app, KeyCode::Backspace);
        settle(&mut app);
        cursor_to(&mut app, "bdir");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        press(&mut app, KeyCode::F(12));
        let items = menu_items(&app);
        assert_eq!(items.len(), 3, "{items:?}");
        assert!(
            items[0].ends_with("bdir") && items[2].ends_with("adir"),
            "{items:?}"
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root);
    }

    #[test]
    fn the_main_menu_and_help_show_the_new_lists() {
        let (_t, mut app) = fixture();
        app.open_main_menu();
        let items = menu_items(&app).join("\n");
        assert!(
            items.contains("즐겨찾기") && items.contains("최근 경로"),
            "{items}"
        );
        app.menu = None;
        app.open_help();
        let help = page_text(&app);
        assert!(help.contains("F11") && help.contains("즐겨찾기"), "{help}");
        assert!(help.contains("F12") && help.contains("최근 경로"), "{help}");
    }

    // ---- HDIR-153: quick view ----

    mod quick_view {
        use super::*;

        const CTRL: KeyModifiers = KeyModifiers::CONTROL;

        fn quick_app() -> (TempDir, App) {
            let (t, mut app) = fixture();
            app.preview_debounce = Duration::ZERO;
            (t, app)
        }

        fn toggle(app: &mut App) {
            press_mods(app, KeyCode::Char('q'), CTRL);
        }

        /// The text of columns `from..to` of every row.
        fn cols(app: &mut App, w: u16, h: u16, from: u16, to: u16) -> Vec<String> {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            t.draw(|f| app.draw(f)).unwrap();
            let buf = t.backend().buffer().clone();
            (0..h)
                .map(|y| (from..to).map(|x| buf[(x, y)].symbol()).collect::<String>())
                .collect()
        }

        fn left(app: &mut App) -> String {
            cols(app, 100, 20, 0, 50).join("\n")
        }

        fn right(app: &mut App) -> String {
            cols(app, 100, 20, 50, 100).join("\n")
        }

        #[test]
        fn toggle_on_previews_the_cursor_file_in_the_inactive_panel_area() {
            let (t, mut app) = quick_app();
            fs::write(t.path().join("my 'q' 파일.txt"), "hello quick\n둘째 줄\n").unwrap();
            app.active_panel_mut().reload();
            cursor_to(&mut app, "my 'q' 파일.txt");
            assert_eq!(draw_text(&mut app, 100, 20).matches("bdir").count(), 2);
            toggle(&mut app);
            app.tick();
            assert!(app.preview_pending(), "computed on a worker, not inline");
            settle_preview(&mut app);
            let r = right(&mut app).replace(' ', "");
            assert!(r.contains("미리보기:my'q'파일.txt"), "{r}");
            assert!(r.contains("helloquick"), "{r}");
            assert!(r.contains("둘째줄"), "{r}");
            // the active panel keeps its listing, the other one is covered
            let l = left(&mut app);
            assert!(l.contains("bdir") && l.contains("adir"), "{l}");
            assert!(!right(&mut app).contains("bdir"));
            assert_eq!(app.active, 0);
        }

        #[test]
        fn moving_the_cursor_updates_the_preview() {
            let (_t, mut app) = quick_app();
            let log = counting_runner(&mut app);
            cursor_to(&mut app, "f.txt");
            toggle(&mut app);
            settle_preview(&mut app);
            assert!(right(&mut app).contains("content of f.txt"));
            cursor_to(&mut app, "bdir");
            press(&mut app, KeyCode::Up); // adir
            press(&mut app, KeyCode::Down); // bdir
            press(&mut app, KeyCode::Down); // f.txt
            press(&mut app, KeyCode::Up); // bdir
            settle_preview(&mut app);
            let r = right(&mut app);
            assert!(r.contains("content of bdir"), "{r}");
            assert!(!r.contains("content of f.txt"), "{r}");
            assert!(log.lock().unwrap().contains(&"bdir".to_string()));
        }

        #[test]
        fn a_folder_shows_the_summary() {
            let (_t, mut app) = quick_app();
            cursor_to(&mut app, "adir");
            toggle(&mut app);
            settle_preview(&mut app);
            let r = right(&mut app).replace(' ', "");
            assert!(r.contains("폴더0개,파일1개"), "{r}");
            assert!(r.contains("총크기"), "{r}");
        }

        #[test]
        fn toggle_off_restores_the_panel_exactly() {
            let (_t, mut app) = quick_app();
            let log = counting_runner(&mut app);
            // the other panel has its own cursor and selection
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::Char(' '));
            cursor_to(&mut app, "bdir");
            let want = (
                app.panels[1].cwd.clone(),
                app.panels[1].cursor,
                app.panels[1].selected.clone(),
            );
            assert!(!want.2.is_empty());
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "adir");
            toggle(&mut app);
            settle_preview(&mut app);
            assert!(!right(&mut app).contains("bdir"));
            toggle(&mut app);
            app.tick();
            assert!(!app.quick_view);
            assert_eq!(
                (
                    app.panels[1].cwd.clone(),
                    app.panels[1].cursor,
                    app.panels[1].selected.clone()
                ),
                want
            );
            assert!(right(&mut app).contains("bdir"), "listing is back");
            assert!(app.preview_shown().is_none());
            let seen = log.lock().unwrap().len();
            for _ in 0..5 {
                cursor_to(&mut app, "f.txt");
                app.tick();
                std::thread::sleep(Duration::from_millis(3));
            }
            assert_eq!(log.lock().unwrap().len(), seen, "no work once off");
        }

        #[test]
        fn tab_keeps_quick_view_and_previews_for_the_new_active_panel() {
            let (_t, mut app) = quick_app();
            let _log = counting_runner(&mut app);
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "adir");
            toggle(&mut app);
            settle_preview(&mut app);
            assert!(right(&mut app).contains("content of adir"));
            press(&mut app, KeyCode::Tab);
            assert!(app.quick_view);
            settle_preview(&mut app);
            // now the left half is the preview of the right panel's cursor
            let l = left(&mut app);
            assert!(l.contains("content of f.txt"), "{l}");
            let r = right(&mut app);
            assert!(r.contains("bdir") && !r.contains("content of"), "{r}");
        }

        #[test]
        fn it_is_a_no_op_with_a_message_in_dev_mode() {
            let (_t, mut app) = quick_app();
            app.set_mode(Mode::Dev);
            toggle(&mut app);
            assert!(!app.quick_view);
            assert!(app.status.is_some());
            app.set_mode(Mode::Classic);
            toggle(&mut app);
            assert!(app.quick_view);
            // switching the layout drops it so Classic comes back as it was
            app.set_mode(Mode::Dev);
            app.set_mode(Mode::Classic);
            assert!(!app.quick_view);
        }

        #[test]
        fn narrow_windows_fall_back_and_do_no_preview_work() {
            let (_t, mut app) = quick_app();
            let log = counting_runner(&mut app);
            cursor_to(&mut app, "f.txt");
            toggle(&mut app);
            let rows = draw_text(&mut app, 50, 20);
            assert_eq!(rows.matches("bdir").count(), 2, "both lists: {rows}");
            for _ in 0..5 {
                app.tick();
                std::thread::sleep(Duration::from_millis(3));
            }
            assert!(log.lock().unwrap().is_empty());
            // wide again: it works
            draw_text(&mut app, 100, 20);
            settle_preview(&mut app);
            assert!(right(&mut app).contains("content of f.txt"));
        }

        #[test]
        fn esc_does_not_close_it_and_f3_still_opens_the_viewer() {
            let (_t, mut app) = quick_app();
            cursor_to(&mut app, "f.txt");
            toggle(&mut app);
            press(&mut app, KeyCode::Esc);
            assert!(app.quick_view);
            press(&mut app, KeyCode::F(3));
            assert!(app.viewer.is_some());
        }

        fn ctrl_q(app: &mut App) {
            press_mods(app, KeyCode::Char('q'), KeyModifiers::CONTROL);
        }

        #[test]
        fn the_path_bar_of_the_preview_half_names_the_preview() {
            let (_t, mut app) = quick_app();
            cursor_to(&mut app, "f.txt");
            ctrl_q(&mut app);
            settle_preview(&mut app);
            let rows = cols(&mut app, 100, 20, 0, 100);
            let packed = rows[1].replace(' ', "");
            assert_eq!(packed.matches("경로").count(), 1, "{packed}");
            assert!(packed.contains("빠른보기:f.txt"), "{packed}");
            // it is on the preview's half (the right one while the left is active)
            let right_half: String = cols(&mut app, 100, 20, 50, 100)[1].replace(' ', "");
            assert!(right_half.contains("빠른보기:f.txt"), "{right_half}");
            ctrl_q(&mut app);
            let rows = cols(&mut app, 100, 20, 0, 100);
            assert_eq!(rows[1].replace(' ', "").matches("경로").count(), 2);
        }

        #[test]
        fn the_trash_view_shows_a_note_and_toggles_off_there() {
            let (_t, mut app, _f) = fixture_trash();
            app.preview_debounce = Duration::ZERO;
            app.panel_action(Action::TrashView);
            settle(&mut app);
            assert!(app.trash_views[0].is_some());
            ctrl_q(&mut app);
            assert!(app.quick_view, "toggled from the trash view");
            app.tick();
            let r = right(&mut app).replace(' ', "");
            assert!(r.contains("휴지통에서는미리보기가없음"), "{r}");
            assert!(!app.preview_pending());
            ctrl_q(&mut app);
            assert!(!app.quick_view);
        }

        #[test]
        fn a_loading_panel_shows_loading_not_the_old_preview() {
            let (_t, mut app) = quick_app();
            let _log = counting_runner(&mut app);
            cursor_to(&mut app, "f.txt");
            ctrl_q(&mut app);
            settle_preview(&mut app);
            assert!(right(&mut app).contains("content of f.txt"));
            cursor_to(&mut app, "adir");
            press(&mut app, KeyCode::Enter);
            assert!(app.active_panel().loading.is_some());
            let r = right(&mut app);
            assert!(r.replace(' ', "").contains("읽는중…"), "{r}");
            assert!(!r.contains("content of"), "{r}");
        }

        #[test]
        fn closing_the_viewer_on_the_same_file_does_not_read_it_again() {
            let (_t, mut app) = quick_app();
            let log = counting_runner(&mut app);
            cursor_to(&mut app, "f.txt");
            ctrl_q(&mut app);
            settle_preview(&mut app);
            let reads = log.lock().unwrap().len();
            press(&mut app, KeyCode::F(3));
            assert!(app.viewer.is_some());
            for _ in 0..3 {
                app.tick();
                std::thread::sleep(Duration::from_millis(3));
            }
            press(&mut app, KeyCode::Char('q'));
            assert!(app.viewer.is_none());
            app.tick();
            settle_preview(&mut app);
            std::thread::sleep(Duration::from_millis(20));
            app.tick();
            assert!(right(&mut app).contains("content of f.txt"));
            assert_eq!(log.lock().unwrap().len(), reads, "no second read");
        }

        #[test]
        fn dev_mode_keeps_the_old_preview_while_the_panel_loads() {
            let (_t, mut app) = quick_app();
            let _log = counting_runner(&mut app);
            app.set_mode(Mode::Dev);
            cursor_to(&mut app, "f.txt");
            app.tick();
            settle_preview(&mut app);
            cursor_to(&mut app, "adir");
            press(&mut app, KeyCode::Enter);
            assert!(app.active_panel().loading.is_some());
            let rows = draw_text(&mut app, 100, 30);
            // the panel's own title says it is loading; the preview keeps its text
            assert!(rows.contains("content of f.txt"), "{rows}");
            assert!(rows.contains("미리보기: f.txt"), "{rows}");
        }

        #[test]
        fn no_preview_request_goes_out_while_the_viewer_is_open() {
            let (t, mut app) = quick_app();
            fs::write(t.path().join("g.txt"), "g").unwrap();
            app.active_panel_mut().reload();
            let log = counting_runner(&mut app);
            cursor_to(&mut app, "f.txt");
            ctrl_q(&mut app);
            settle_preview(&mut app);
            app.preview_debounce = Duration::from_millis(120);
            cursor_to(&mut app, "g.txt");
            app.tick(); // g.txt is wanted now, but waits out the debounce
            press(&mut app, KeyCode::F(3));
            assert!(app.viewer.is_some());
            std::thread::sleep(Duration::from_millis(200));
            for _ in 0..3 {
                app.tick();
                std::thread::sleep(Duration::from_millis(3));
            }
            assert!(!log.lock().unwrap().contains(&"g.txt".to_string()));
            press(&mut app, KeyCode::Char('q'));
            settle_preview(&mut app);
            assert!(log.lock().unwrap().contains(&"g.txt".to_string()));
        }

        #[test]
        fn help_and_the_menu_list_quick_view() {
            let (_t, mut app) = quick_app();
            app.open_help();
            let help = page_text(&app);
            assert!(
                help.contains("빠른 보기") && help.contains("Ctrl+Q"),
                "{help}"
            );
            app.screen = None;
            app.open_main_menu();
            let items = menu_items(&app);
            assert!(items[MENU_QUICK].contains("Ctrl+Q"), "{items:?}");
            for _ in 0..MENU_QUICK {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(app.quick_view);
        }
    }

    // ---- HDIR-154: custom columns ----

    mod columns_view {
        use super::*;

        const CTRL: KeyModifiers = KeyModifiers::CONTROL;
        const SETS: &str = "[columns]\nsets = [[\"name\", \"size\", \"mtime\", \"perm\"], [\"name\", \"ext\", \"size\"]]\n";

        fn cycle(app: &mut App) {
            press_mods(app, KeyCode::Char('l'), CTRL);
        }

        fn sets(i: usize, j: usize, app: &App) -> bool {
            app.panels[0].col_set == i && app.panels[1].col_set == j
        }

        #[test]
        fn the_key_cycles_default_two_three_default_for_the_active_panel_only() {
            let (_t, mut app) = configured(SETS, Some("truecolor"));
            assert!(sets(0, 0, &app));
            cycle(&mut app);
            assert!(sets(1, 0, &app));
            cycle(&mut app);
            assert!(sets(2, 0, &app));
            cycle(&mut app);
            assert!(sets(0, 0, &app));
            // per panel: Tab moves the key to the other one
            cycle(&mut app);
            press(&mut app, KeyCode::Tab);
            cycle(&mut app);
            cycle(&mut app);
            assert!(sets(1, 2, &app));
            // Alt+L does the same
            press_mods(&mut app, KeyCode::Char('l'), KeyModifiers::ALT);
            assert!(sets(1, 0, &app));
        }

        #[test]
        fn the_title_shows_the_set_and_the_rows_follow_it() {
            let (_t, mut app) = configured(SETS, Some("truecolor"));
            let before = draw_text(&mut app, 100, 14);
            assert!(!before.contains("[열"), "{before}");
            cycle(&mut app);
            let after = draw_text(&mut app, 100, 14);
            assert!(after.contains("[열 2]"), "{after}");
            // unix modes, or the Windows attribute letters
            let perm = if cfg!(windows) { "---A" } else { "rw" };
            assert!(after.contains(perm), "perm cells: {after}");
            assert_eq!(after.matches("[열").count(), 1, "only the cycled panel");
            cycle(&mut app);
            assert!(draw_text(&mut app, 100, 14).contains("[열 3]"));
            cycle(&mut app);
            app.status = None;
            assert_eq!(draw_text(&mut app, 100, 14), before);
        }

        #[test]
        fn without_extra_sets_the_key_says_so_and_changes_nothing() {
            let (_t, mut app) = fixture();
            cycle(&mut app);
            assert!(sets(0, 0, &app));
            let s = app.status.clone().unwrap();
            assert!(s.contains("sets"), "{s}");
        }

        #[test]
        fn dev_mode_ignores_the_key_with_a_message() {
            let (_t, mut app) = configured(SETS, Some("truecolor"));
            press_mods(&mut app, KeyCode::Char('t'), CTRL);
            assert_eq!(app.mode, Mode::Dev);
            app.status = None;
            cycle(&mut app);
            assert!(sets(0, 0, &app));
            assert!(app.status.is_some());
        }

        #[test]
        fn a_reload_that_drops_sets_puts_the_panels_back_on_the_default() {
            let cfg = config_with(SETS);
            let (_t, mut app) = fixture();
            app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
            cycle(&mut app);
            cycle(&mut app);
            assert!(sets(2, 0, &app));
            fs::write(cfg.path().join("config.toml"), "").unwrap();
            app.reload_config();
            settle_task(&mut app);
            assert!(sets(0, 0, &app));
        }

        #[test]
        fn the_loader_resolves_owner_names_only_while_a_set_shows_them() {
            let cfg = config_with("[columns]\nsets = [[\"name\", \"owner\"]]\n");
            let (_t, mut app) = fixture();
            assert!(!app.loader.wants_owner());
            app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
            assert!(app.loader.wants_owner());
            fs::write(cfg.path().join("config.toml"), "").unwrap();
            app.reload_config();
            settle_task(&mut app);
            assert!(!app.loader.wants_owner());
            fs::write(
                cfg.path().join("config.toml"),
                SETS.replace("perm", "owner"),
            )
            .unwrap();
            app.reload_config();
            settle_task(&mut app);
            assert!(app.loader.wants_owner());
        }

        #[test]
        fn owner_names_are_there_right_after_startup() {
            let cfg = config_with("[columns]\nsets = [[\"name\", \"owner\"]]\n");
            let (_t, mut app) = fixture();
            app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
            settle(&mut app);
            for p in &app.panels {
                let e = p.entries.iter().find(|e| e.name == "f.txt").unwrap();
                #[cfg(unix)]
                assert!(e.extra.owner.is_some(), "{:?}", e.extra);
                #[cfg(not(unix))]
                let _ = e;
            }
        }

        #[test]
        fn help_and_the_menu_list_the_key() {
            let (_t, mut app) = configured(SETS, Some("truecolor"));
            app.open_help();
            let help = page_text(&app);
            assert!(
                help.contains("열 구성") && help.contains("Ctrl+L"),
                "{help}"
            );
            app.screen = None;
            app.open_main_menu();
            let items = menu_items(&app);
            assert!(items[MENU_COLUMNS].contains("Ctrl+L"), "{items:?}");
            for _ in 0..MENU_COLUMNS {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(sets(1, 0, &app));
        }
    }

    // ---- HDIR-148: find files ----

    mod find_files {
        use super::*;

        /// `.., adir, bdir, f.txt, .h`; adir holds inner.txt, 한글 폴더 and
        /// sub folders hold files with text.
        fn find_app() -> (TempDir, App) {
            let (t, mut app) = fixture();
            let r = t.path();
            fs::write(r.join("adir/inner.txt"), "first\nthe Needle is here\n").unwrap();
            fs::create_dir(r.join("bdir/한글 폴더")).unwrap();
            fs::write(r.join("bdir/한글 폴더/내 파일.md"), "찾을 글자\n").unwrap();
            fs::write(r.join("bdir/it's q.rs"), "fn needle() {}\n").unwrap();
            fs::write(r.join(".h"), "needle").unwrap();
            app.panels[0].reload();
            (t, app)
        }

        fn alt_f7(app: &mut App) {
            press_mods(app, KeyCode::F(7), KeyModifiers::ALT);
        }

        fn type_text(app: &mut App, text: &str) {
            for c in text.chars() {
                press(app, KeyCode::Char(c));
            }
        }

        /// Tick until the search is no longer running (5s timeout).
        fn settle_search(app: &mut App) {
            let start = Instant::now();
            while app.search.as_ref().is_some_and(|s| s.running()) {
                assert!(start.elapsed() < Duration::from_secs(5), "search timed out");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn find(app: &mut App, pattern: &str, text: &str) {
            alt_f7(app);
            type_text(app, pattern);
            press(app, KeyCode::Enter);
            type_text(app, text);
            press(app, KeyCode::Enter);
            settle_search(app);
        }

        fn rels(app: &App) -> Vec<String> {
            app.search
                .as_ref()
                .expect("results open")
                .hits
                .iter()
                .map(|h| h.rel.to_string_lossy().replace('\\', "/"))
                .collect()
        }

        #[test]
        fn alt_f7_asks_the_name_then_the_text_which_may_stay_empty() {
            let (_t, mut app) = find_app();
            alt_f7(&mut app);
            assert!(matches!(
                app.dialog,
                Some((Dialog::Input { .. }, PendingAction::FindName))
            ));
            type_text(&mut app, "*.txt");
            press(&mut app, KeyCode::Enter);
            assert!(matches!(
                &app.dialog,
                Some((Dialog::Input { .. }, PendingAction::FindText { pattern })) if pattern == "*.txt"
            ));
            press(&mut app, KeyCode::Enter); // empty: names only
            assert!(app.dialog.is_none());
            settle_search(&mut app);
            assert_eq!(rels(&app), ["adir/inner.txt", "f.txt"]);
        }

        #[test]
        fn the_letter_key_and_the_menu_open_it_too() {
            let (_t, mut app) = find_app();
            press_mods(&mut app, KeyCode::Char('g'), KeyModifiers::ALT);
            assert!(matches!(app.dialog, Some((_, PendingAction::FindName))));
            press(&mut app, KeyCode::Esc);
            assert!(
                app.dialog.is_none() && app.search.is_none(),
                "Esc asks nothing"
            );
            app.open_main_menu();
            assert!(menu_items(&app).iter().any(|i| i.contains("Alt+F7")));
            for _ in 0..MENU_FIND {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(matches!(app.dialog, Some((_, PendingAction::FindName))));
        }

        #[test]
        fn esc_in_the_second_question_starts_nothing() {
            let (_t, mut app) = find_app();
            alt_f7(&mut app);
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Esc);
            assert!(app.dialog.is_none() && app.search.is_none());
        }

        #[test]
        fn an_empty_name_finds_everything_below_and_hidden_follows_the_panel() {
            let (_t, mut app) = find_app();
            find(&mut app, "", "needle");
            assert_eq!(
                rels(&app),
                ["adir/inner.txt", "bdir/it's q.rs"],
                "the hidden .h is left out"
            );
            app.search = None;
            press(&mut app, KeyCode::Char('.')); // show hidden
            find(&mut app, "", "needle");
            assert_eq!(rels(&app), [".h", "adir/inner.txt", "bdir/it's q.rs"]);
        }

        #[test]
        fn content_hits_carry_the_line_and_a_snippet() {
            let (_t, mut app) = find_app();
            find(&mut app, "*.txt", "NEEDLE");
            let v = app.search.as_ref().unwrap();
            assert_eq!(v.hits.len(), 1);
            assert_eq!(v.hits[0].line, Some((2, "the Needle is here".to_string())));
            assert!(v.status().contains('1'), "{}", v.status());
            let text = draw_text(&mut app, 80, 12);
            let at = format!("adir{}inner.txt", std::path::MAIN_SEPARATOR);
            assert!(
                text.contains(&format!("{at}:2  the Needle is here")),
                "{text}"
            );
            assert!(
                text.contains("1개 찾음") || text.contains("1 found"),
                "{text}"
            );
        }

        #[test]
        fn korean_names_and_text_are_found() {
            let (_t, mut app) = find_app();
            find(&mut app, "한글", "");
            assert_eq!(rels(&app), ["bdir/한글 폴더"]);
            app.search = None;
            find(&mut app, "*.md", "찾을");
            assert_eq!(rels(&app), ["bdir/한글 폴더/내 파일.md"]);
        }

        #[test]
        fn the_page_shows_a_name_hit_and_a_content_hit() {
            let (_t, mut app) = find_app();
            find(&mut app, "*", "needle");
            let text = draw_text(&mut app, 80, 12);
            let at = format!("adir{}inner.txt:2", std::path::MAIN_SEPARATOR);
            assert!(text.contains(&at), "{text}");
            assert!(text.contains("needle()"), "{text}");
            app.search = None;
            find(&mut app, "bdir", "");
            let text = draw_text(&mut app, 80, 12);
            assert!(text.contains("bdir"), "{text}");
            assert!(!text.contains(":1"), "no line for a name hit: {text}");
        }

        #[test]
        fn enter_goes_to_the_folder_with_the_cursor_on_the_file() {
            let (_t, mut app) = find_app();
            find(&mut app, "*.rs", "");
            assert_eq!(rels(&app), ["bdir/it's q.rs"]);
            press(&mut app, KeyCode::Enter);
            assert!(app.search.is_none());
            settle(&mut app);
            assert!(
                app.panels[0].cwd.ends_with("bdir"),
                "{:?}",
                app.panels[0].cwd
            );
            assert_eq!(name_at(&app, 0), "it's q.rs");
        }

        #[test]
        fn enter_on_a_folder_hit_lands_on_that_folder_in_its_parent() {
            let (_t, mut app) = find_app();
            find(&mut app, "한글", "");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            assert!(
                app.panels[0].cwd.ends_with("bdir"),
                "{:?}",
                app.panels[0].cwd
            );
            assert_eq!(name_at(&app, 0), "한글 폴더");
        }

        #[test]
        fn keys_move_the_cursor_through_the_hits() {
            let (_t, mut app) = find_app();
            find(&mut app, "*", "needle");
            // the cursor keeps the hit it was on while the list is sorted at
            // the end, so where that is depends on the arrival order
            press(&mut app, KeyCode::Home);
            assert_eq!(app.search.as_ref().unwrap().cursor, 0);
            press(&mut app, KeyCode::Down);
            assert_eq!(app.search.as_ref().unwrap().cursor, 1);
            press(&mut app, KeyCode::Down);
            assert_eq!(app.search.as_ref().unwrap().cursor, 1, "last hit");
            press(&mut app, KeyCode::Home);
            assert_eq!(app.search.as_ref().unwrap().cursor, 0);
            press(&mut app, KeyCode::End);
            assert_eq!(app.search.as_ref().unwrap().cursor, 1);
            press(&mut app, KeyCode::PageUp);
            assert_eq!(app.search.as_ref().unwrap().cursor, 0);
            press(&mut app, KeyCode::PageDown);
            assert_eq!(app.search.as_ref().unwrap().cursor, 1);
            press(&mut app, KeyCode::Up);
            assert_eq!(app.search.as_ref().unwrap().cursor, 0);
        }

        #[test]
        fn f3_views_the_hit_and_esc_returns_to_the_results() {
            let (_t, mut app) = find_app();
            // the search root is the panel's folder, however it is spelled
            let root = app.panels[0].cwd.clone();
            find(&mut app, "*.txt", "needle");
            press(&mut app, KeyCode::F(3));
            let v = app.viewer.as_ref().expect("viewer open");
            assert_eq!(v.path, root.join("adir").join("inner.txt"));
            press(&mut app, KeyCode::Esc);
            assert!(app.viewer.is_none());
            assert!(app.search.is_some(), "back on the results");
        }

        #[test]
        fn f3_on_a_folder_hit_does_nothing_and_f4_queues_the_editor() {
            let (_t, mut app) = find_app();
            let root = app.panels[0].cwd.clone();
            find(&mut app, "한글", "");
            press(&mut app, KeyCode::F(3));
            assert!(app.viewer.is_none());
            app.search = None;
            app.editor_vars = (None, Some("ed".into()));
            find(&mut app, "*.rs", "");
            press(&mut app, KeyCode::F(4));
            let job = app.pending_edit.as_ref().expect("edit queued");
            let want = root.join("bdir").join("it's q.rs");
            assert_eq!(job.argv.last(), Some(&want.into_os_string()));
        }

        #[test]
        fn a_message_set_on_the_results_page_is_shown_there() {
            let (_t, mut app) = find_app();
            find(&mut app, "*.rs", "");
            app.editor_vars = (None, Some("ed \"unclosed".into()));
            press(&mut app, KeyCode::F(4));
            assert!(app.pending_edit.is_none());
            let msg = app.status.clone().expect("the editor error is set");
            let text = draw_text(&mut app, 120, 12);
            assert!(text.contains(&msg), "{msg} not in {text}");
        }

        #[test]
        fn the_title_names_the_folder_searched() {
            let (_t, mut app) = find_app();
            find(&mut app, "*.rs", "");
            let want = ui::tilde_path(&app.panels[0].cwd);
            let text = draw_text(&mut app, 160, 12);
            assert!(text.contains(&want), "{want} not in {text}");
        }

        #[test]
        fn esc_stops_a_running_search_keeping_hits_then_closes() {
            let (_t, mut app) = find_app();
            find(&mut app, "*", "needle");
            // as if the worker were still going
            app.search.as_mut().unwrap().state = crate::search_view::State::Running;
            press(&mut app, KeyCode::Esc);
            let v = app.search.as_ref().expect("results stay");
            assert_eq!(v.state, crate::search_view::State::Cancelled);
            assert_eq!(v.hits.len(), 2);
            press(&mut app, KeyCode::Esc);
            assert!(app.search.is_none());
        }

        #[test]
        fn a_search_waits_while_the_walkers_are_taken_and_says_so() {
            use std::sync::atomic::Ordering::SeqCst;
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_t, mut app) = find_app();
            // walkers stuck on a dead mount hold every slot
            app.walkers_live.store(TREE_WALKERS, SeqCst);
            alt_f7(&mut app);
            type_text(&mut app, "*.txt");
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Enter);
            let v = app.search.as_ref().expect("the page opens");
            assert_eq!(v.state, crate::search_view::State::Waiting);
            app.tick();
            assert!(app.search.as_ref().unwrap().running(), "still waiting");
            let text = draw_text(&mut app, 80, 8);
            assert!(text.contains("Waiting"), "{text}");
            assert_eq!(app.walkers_live.load(SeqCst), TREE_WALKERS, "none started");
            // one is gone: it starts by itself
            app.walkers_live.store(0, SeqCst);
            settle_search(&mut app);
            assert_eq!(rels(&app), ["adir/inner.txt", "f.txt"]);
            let start = Instant::now();
            while app.walkers_live.load(SeqCst) != 0 {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// A search still running, with hits that arrive out of order.
        fn running_search(app: &mut App) -> std::sync::mpsc::SyncSender<crate::search_view::Msg> {
            use crate::search_view::{Msg, SearchView, State};
            let root = app.panels[0].cwd.clone();
            let (mut v, tx) = SearchView::fed(root, State::Running);
            for rel in ["f.txt", "adir/inner.txt"] {
                let hit = crate::search::Hit {
                    rel: rel.into(),
                    is_dir: false,
                    line: None,
                };
                tx.send(Msg::Hit(hit)).unwrap();
            }
            v.poll();
            app.search = Some(v);
            tx
        }

        fn finish_search(app: &mut App, tx: &std::sync::mpsc::SyncSender<crate::search_view::Msg>) {
            let sum = crate::search::Summary::default();
            tx.send(crate::search_view::Msg::Done(sum)).unwrap();
            app.tick();
            assert!(!app.search.as_ref().unwrap().running());
        }

        #[test]
        fn the_hit_viewed_while_the_search_ends_is_the_one_edited_after() {
            let (_t, mut app) = find_app();
            let root = app.panels[0].cwd.clone();
            let tx = running_search(&mut app);
            press(&mut app, KeyCode::F(3)); // the first row: f.txt
            assert_eq!(app.viewer.as_ref().unwrap().path, root.join("f.txt"));
            finish_search(&mut app, &tx); // sorted while the viewer is open
            press(&mut app, KeyCode::Esc);
            assert!(app.viewer.is_none() && app.search.is_some());
            app.editor_vars = (None, Some("ed".into()));
            press(&mut app, KeyCode::F(4));
            let job = app.pending_edit.as_ref().expect("edit queued");
            assert_eq!(job.argv.last(), Some(&root.join("f.txt").into_os_string()));
        }

        #[test]
        fn enter_after_the_search_ended_goes_to_the_hit_that_was_shown() {
            let (_t, mut app) = find_app();
            let tx = running_search(&mut app);
            finish_search(&mut app, &tx);
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            assert_eq!(name_at(&app, 0), "f.txt");
        }

        #[test]
        fn esc_on_a_finished_search_closes_at_once() {
            let (_t, mut app) = find_app();
            find(&mut app, "*", "");
            press(&mut app, KeyCode::Esc);
            assert!(app.search.is_none());
        }

        #[test]
        fn find_files_is_in_the_help() {
            let (_t, mut app) = find_app();
            app.open_help();
            let help = page_text(&app);
            assert!(
                help.contains("Alt+F7") && help.contains("파일 찾기"),
                "{help}"
            );
        }
    }

    // ---- HDIR-97: directory tree ----

    fn settle_tree(app: &mut App) {
        let start = Instant::now();
        loop {
            app.tick();
            let busy = app.tree.as_ref().is_some_and(|t| {
                t.rows()
                    .iter()
                    .any(|r| r.kind == crate::tree::RowKind::Loading)
            });
            if !busy {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "tree load timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn alt_f10(app: &mut App) {
        press_mods(app, KeyCode::F(10), KeyModifiers::ALT);
    }

    /// Tree reads stay inside `root`: folders above it list as empty.
    fn tree_inside(app: &mut App, root: &Path) {
        let root = crate::platform::canonicalize(root).unwrap();
        app.tree_reader = Arc::new(move |p: &Path, h: bool| {
            if p.starts_with(&root) {
                crate::tree::read_subdirs(p, h)
            } else {
                Ok(Vec::new())
            }
        });
    }

    #[test]
    fn tree_reads_run_at_most_four_at_once_and_all_finish() {
        let (t, mut app) = fixture();
        let mut deep = t.path().to_path_buf();
        for i in 0..8 {
            deep = deep.join(format!("d{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        app.panels[0] = Panel::new(&deep);
        let gate = Arc::new(Mutex::new(()));
        let held = gate.lock().unwrap();
        let (now, max) = (
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        );
        let (g, n, m) = (Arc::clone(&gate), Arc::clone(&now), Arc::clone(&max));
        app.tree_reader = Arc::new(move |_p: &Path, _h: bool| {
            let k = n.fetch_add(1, Ordering::SeqCst) + 1;
            m.fetch_max(k, Ordering::SeqCst);
            drop(g.lock().unwrap());
            n.fetch_sub(1, Ordering::SeqCst);
            Ok(Vec::new())
        });
        alt_f10(&mut app);
        std::thread::sleep(Duration::from_millis(50));
        app.tick();
        assert!(max.load(Ordering::SeqCst) <= TREE_READERS);
        assert!(!app.tree_queue.is_empty(), "the rest wait");
        drop(held);
        settle_tree(&mut app);
        assert!(max.load(Ordering::SeqCst) <= TREE_READERS);
        assert!(app.tree_queue.is_empty());
        // reopening drops what an older tree still waited for
        let held = gate.lock().unwrap();
        let chain = crate::platform::canonicalize(&deep)
            .unwrap()
            .ancestors()
            .count();
        for _ in 0..3 {
            alt_f10(&mut app); // closes
            alt_f10(&mut app); // opens again
        }
        assert!(app.tree_queue.len() <= chain, "only the newest tree waits");
        assert!(max.load(Ordering::SeqCst) <= TREE_READERS);
        drop(held);
        settle_tree(&mut app);
    }

    // ---- HDIR-165: expand all / collapse all ----

    use std::sync::atomic::AtomicUsize;

    /// How a test holds the fake disk's reads.
    struct Gate {
        permits: Arc<AtomicUsize>,
        entered: Arc<AtomicUsize>,
        /// Folders whose device lookup waits (a dead mount), and how many
        /// lookups wait now.
        held: Arc<Mutex<Vec<PathBuf>>>,
        stuck: Arc<AtomicUsize>,
        /// Device lookups made below the fake disk's root.
        stats: Arc<AtomicUsize>,
    }

    impl Gate {
        /// The device lookup of `dir` waits until [`Gate::release`].
        fn hold(&self, dir: &Path) {
            self.held.lock().unwrap().push(dir.to_path_buf());
        }

        fn release(&self) {
            self.held.lock().unwrap().clear();
        }

        /// Wait until `n` lookups wait on held folders.
        fn wait_stuck(&self, n: usize) {
            wait_until("lookups held", || self.stuck.load(Ordering::SeqCst) >= n);
        }

        fn stats(&self) -> usize {
            self.stats.load(Ordering::SeqCst)
        }

        /// Reads allowed to finish from now on.
        fn set(&self, n: usize) {
            self.permits.store(n, Ordering::SeqCst);
        }

        fn entered(&self) -> usize {
            self.entered.load(Ordering::SeqCst)
        }

        /// Wait until `n` reads have started (and so are held or done).
        fn wait_entered(&self, n: usize) {
            wait_until("reads started", || self.entered.load(Ordering::SeqCst) >= n);
        }
    }

    /// The device lookup of a test tree: one device for the tree and the
    /// folders above it (a search walks up to the root: nothing else is
    /// entered), another for the rest; `gate` can hold a folder's lookup.
    fn gated_device(app: &mut App, root: &Path, gate: &Gate) {
        let root = root.to_path_buf();
        let (held, stuck, stats) = (
            Arc::clone(&gate.held),
            Arc::clone(&gate.stuck),
            Arc::clone(&gate.stats),
        );
        app.tree_device = Arc::new(move |p: &Path| {
            if p.starts_with(&root) && p != root {
                stats.fetch_add(1, Ordering::SeqCst);
            }
            if held.lock().unwrap().iter().any(|h| h == p) {
                stuck.fetch_add(1, Ordering::SeqCst);
                let start = Instant::now();
                while held.lock().unwrap().iter().any(|h| h == p)
                    && start.elapsed() < Duration::from_secs(10)
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                stuck.fetch_sub(1, Ordering::SeqCst);
            }
            Some(if p.starts_with(&root) || root.starts_with(p) {
                1
            } else {
                8
            })
        });
    }

    /// Real folders (read for real), with only the device lookup gated.
    fn real_disk(app: &mut App, root: &Path) -> Gate {
        let gate = Gate {
            permits: Arc::new(AtomicUsize::new(usize::MAX / 2)),
            entered: Arc::new(AtomicUsize::new(0)),
            held: Arc::default(),
            stuck: Arc::default(),
            stats: Arc::default(),
        };
        gated_device(app, root, &gate);
        gate
    }

    /// A fake disk under the panel's folder: `spec` is (folder relative to
    /// it, its subfolders; a trailing `>` makes a link); folders in `fail`
    /// cannot be read. Every read waits for a permit, so a test can hold
    /// the walker; what is returned is the permit count.
    fn fake_disk(app: &mut App, root: &Path, spec: &[(&str, &[&str])], fail: &[&str]) -> Gate {
        use crate::tree::Sub;
        let mut disk: std::collections::HashMap<PathBuf, Vec<Sub>> = Default::default();
        for (rel, names) in spec {
            let dir = if rel.is_empty() {
                root.to_path_buf()
            } else {
                root.join(rel)
            };
            let subs = names
                .iter()
                .map(|n| Sub {
                    name: n.trim_end_matches('>').to_string(),
                    path: dir.join(n.trim_end_matches('>')),
                    link: n.ends_with('>'),
                })
                .collect();
            disk.insert(dir, subs);
        }
        let fail: Vec<PathBuf> = fail.iter().map(|f| root.join(f)).collect();
        let permits = Arc::new(AtomicUsize::new(usize::MAX / 2));
        let p = Arc::clone(&permits);
        let entered = Arc::new(AtomicUsize::new(0));
        let e = Arc::clone(&entered);
        app.tree_reader = Arc::new(move |dir: &Path, _hidden: bool| {
            e.fetch_add(1, Ordering::SeqCst);
            let start = Instant::now();
            loop {
                let n = p.load(Ordering::SeqCst);
                if n > 0
                    && p.compare_exchange(n, n - 1, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                {
                    break;
                }
                if start.elapsed() > Duration::from_secs(10) {
                    return Err("test gate".into());
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if fail.iter().any(|f| f == dir) {
                return Err("denied".into());
            }
            Ok(disk.get(dir).cloned().unwrap_or_default())
        });
        let gate = Gate {
            permits,
            entered,
            held: Arc::default(),
            stuck: Arc::default(),
            stats: Arc::default(),
        };
        gated_device(app, root, &gate);
        gate
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Tick until the walk is over and everything it opened is read.
    fn settle_walk(app: &mut App) {
        wait_until("the walk ends", || {
            app.tick();
            app.tree_walk.is_none()
        });
        settle_tree(app);
    }

    fn live(app: &App) -> usize {
        app.walkers_live.load(Ordering::SeqCst)
    }

    /// The tree's rows as drawn text, `prefix mark name` per line.
    fn tree_lines(app: &App) -> Vec<String> {
        app.tree
            .as_ref()
            .unwrap()
            .rows()
            .iter()
            .map(|r| crate::tree::row_text(r, false))
            .collect()
    }

    const WALK_DISK: &[(&str, &[&str])] = &[
        ("", &["a", "b", "c"]),
        ("a", &["a1", "a2"]),
        ("a/a1", &["deep"]),
    ];

    /// [`fixture`] in a folder whose name ends the way the tests' folder
    /// names do: no assertion may take the temp folder for one of theirs.
    fn fixture_suffix(suffix: &str) -> (TempDir, App) {
        let tmp = tempfile::Builder::new().suffix(suffix).tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("adir")).unwrap();
        fs::create_dir(root.join("bdir")).unwrap();
        let app = App::new(root.to_path_buf(), root.to_path_buf());
        (tmp, app)
    }

    fn open_walk_tree() -> (TempDir, App, PathBuf, Gate) {
        let (t, mut app) = fixture_suffix("a1");
        let root = app.panels[0].cwd.clone();
        let permits = fake_disk(&mut app, &root, WALK_DISK, &[]);
        alt_f10(&mut app);
        settle_tree(&mut app);
        (t, app, root, permits)
    }

    #[test]
    fn star_opens_every_folder_below_the_cursor_folder_and_reports_it() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app, root, _p) = open_walk_tree();
            press(&mut app, KeyCode::Char('*'));
            assert!(app.tree_walk.is_some(), "a walk started");
            settle_walk(&mut app);
            for rel in ["a", "a/a1", "a/a1/deep", "a/a2", "b", "c"] {
                assert!(
                    app.tree.as_ref().unwrap().is_expanded(&root.join(rel)),
                    "{rel} is open: {:?}",
                    tree_lines(&app)
                );
            }
            let lines = tree_lines(&app);
            assert!(!lines.iter().any(|l| l.contains("Loading")), "{lines:?}");
            assert!(
                lines.iter().any(|l| l.ends_with("    deep")),
                "an empty open folder has a blank mark: {lines:?}"
            );
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("Expanded 7 folders"), "{text}");
        });
    }

    #[test]
    fn the_walk_shows_progress_and_esc_stops_it_before_closing() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app, root, permits) = open_walk_tree();
            permits.set(0); // the worker waits
            let n = permits.entered();
            press(&mut app, KeyCode::Char('*'));
            permits.wait_entered(n + 1);
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("Expanding"), "{text}");
            assert!(text.contains("Esc stop"), "{text}");
            press(&mut app, KeyCode::Esc);
            assert!(app.tree.is_some(), "the first Esc keeps the tree");
            assert!(app.tree_walk.is_none());
            // what the stopped worker finds later is not applied
            permits.set(usize::MAX / 2);
            wait_until("the worker is gone", || live(&app) == 0);
            app.tick();
            assert!(!app.tree.as_ref().unwrap().is_expanded(&root.join("a")));
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("Stopped"), "{text}");
            press(&mut app, KeyCode::Esc);
            assert!(app.tree.is_none(), "the second Esc closes");
        });
    }

    #[test]
    fn closing_the_tree_stops_the_walk_and_drops_what_waited() {
        for close in 0..3 {
            let (t, mut app) = fixture();
            let mut deep = t.path().to_path_buf();
            for i in 0..8 {
                deep = deep.join(format!("d{i}"));
            }
            fs::create_dir_all(&deep).unwrap();
            app.panels[0] = Panel::new(&deep);
            let permits = fake_disk(&mut app, &deep, WALK_DISK, &[]);
            permits.set(0);
            alt_f10(&mut app);
            press(&mut app, KeyCode::Char('*'));
            assert!(app.tree_walk.is_some());
            assert!(!app.tree_queue.is_empty(), "reads wait behind the readers");
            let generation = app.tree_gen;
            match close {
                0 => press(&mut app, KeyCode::Enter),
                1 => {
                    press(&mut app, KeyCode::Esc); // stops the walk
                    press(&mut app, KeyCode::Esc);
                }
                _ => {
                    alt_f10(&mut app);
                    alt_f10(&mut app);
                }
            }
            assert!(app.tree.is_none(), "case {close}");
            assert!(app.tree_walk.is_none(), "case {close}");
            assert!(app.tree_queue.is_empty(), "case {close}: queued reads");
            assert!(app.tree_gen > generation, "case {close}: late reads void");
            permits.set(usize::MAX / 2);
            wait_until("workers end", || live(&app) == 0);
        }
        // opening a tree again also drops the old one's walk and queue
        let (_t, mut app, _root, permits) = open_walk_tree();
        permits.set(0);
        press(&mut app, KeyCode::Char('*'));
        app.open_tree();
        assert!(app.tree_walk.is_none());
        permits.set(usize::MAX / 2);
        wait_until("workers end", || live(&app) == 0);
    }

    #[test]
    fn a_walk_stuck_on_a_dead_mount_blocks_neither_esc_nor_the_ui_and_cannot_pile_up() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app, _root, permits) = open_walk_tree();
            permits.set(0);
            let n = permits.entered();
            press(&mut app, KeyCode::Char('*'));
            permits.wait_entered(n + 1); // inside the read
            assert_eq!(live(&app), 1);
            press(&mut app, KeyCode::Esc); // returns although the worker is stuck
            assert_eq!(live(&app), 1, "still stuck, abandoned");
            press(&mut app, KeyCode::Char('*'));
            permits.wait_entered(n + 2);
            press(&mut app, KeyCode::Esc);
            assert_eq!(live(&app), 2);
            press(&mut app, KeyCode::Char('*'));
            assert!(app.tree_walk.is_none(), "a third one is refused");
            assert_eq!(live(&app), 2, "no thread piled up");
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("still"), "{text}");
            permits.set(usize::MAX / 2);
            wait_until("stuck workers end", || live(&app) == 0);
            press(&mut app, KeyCode::Char('*'));
            assert!(app.tree_walk.is_some(), "allowed again");
            settle_walk(&mut app);
        });
    }

    #[test]
    fn the_walk_stops_at_the_cap_and_unread_folders_stay_closed() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app, root, _p) = open_walk_tree();
            app.tree_walk_cap = 3;
            press(&mut app, KeyCode::Char('*'));
            settle_walk(&mut app);
            let tree = app.tree.as_ref().unwrap();
            assert!(tree.is_expanded(&root.join("a")) && tree.is_expanded(&root.join("b")));
            assert!(!tree.is_expanded(&root.join("c")), "never read");
            let lines = tree_lines(&app);
            assert!(lines.iter().any(|l| l.ends_with("[+] c")), "{lines:?}");
            assert!(!lines.iter().any(|l| l.contains("Loading")), "{lines:?}");
            let text = draw_text(&mut app, 80, 24);
            assert!(
                text.contains("3 folders") && text.contains("limit"),
                "{text}"
            );
        });
    }

    #[test]
    fn the_note_names_the_limit_that_stopped_the_walk() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app, _root, _p) = open_walk_tree();
            app.tree_walk_listed_cap = 2;
            press(&mut app, KeyCode::Char('*'));
            settle_walk(&mut app);
            let text = draw_text(&mut app, 100, 24);
            assert!(text.contains("subfolders listed"), "{text}");
            assert!(
                !text.contains(&format!("limit {}", app.tree_walk_cap)),
                "{text}"
            );
            assert!(text.contains("limit 2"), "{text}");
        });
    }

    #[test]
    fn an_unreadable_folder_shows_its_error_and_the_walk_goes_on() {
        let (t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        fake_disk(&mut app, &root, WALK_DISK, &["a"]);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('*'));
        settle_walk(&mut app);
        let lines = tree_lines(&app);
        assert!(lines.iter().any(|l| l.contains("denied")), "{lines:?}");
        assert!(app.tree.as_ref().unwrap().is_expanded(&root.join("b")));
        drop(t);
    }

    #[test]
    fn the_walk_reads_hidden_folders_only_when_the_panel_shows_them() {
        for hidden in [false, true] {
            let (_t, mut app) = fixture();
            let root = app.panels[0].cwd.clone();
            app.panels[0].show_hidden = hidden;
            let seen = Arc::new(Mutex::new(Vec::new()));
            let s = Arc::clone(&seen);
            app.tree_reader = Arc::new(move |_p: &Path, h: bool| {
                s.lock().unwrap().push(h);
                Ok(Vec::new())
            });
            app.tree_device = Arc::new(|_| None);
            alt_f10(&mut app);
            settle_tree(&mut app);
            seen.lock().unwrap().clear();
            press(&mut app, KeyCode::Char('*'));
            settle_walk(&mut app);
            let seen = seen.lock().unwrap();
            assert!(!seen.is_empty(), "{root:?}");
            assert!(seen.iter().all(|h| *h == hidden), "{hidden}: {seen:?}");
        }
    }

    #[test]
    fn star_and_underscore_do_nothing_on_a_link_or_a_favorite_row_and_say_so() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app) = fixture();
            let root = app.panels[0].cwd.clone();
            fake_disk(&mut app, &root, &[("", &["a", "lnk>"])], &[]);
            alt_f10(&mut app);
            settle_tree(&mut app);
            press(&mut app, KeyCode::Char('*'));
            settle_walk(&mut app);
            // a link
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("lnk"));
            let before = tree_lines(&app);
            for c in ['*', '_'] {
                press(&mut app, KeyCode::Char(c));
                assert!(app.tree_walk.is_none());
                assert_eq!(tree_lines(&app), before);
                let text = draw_text(&mut app, 80, 24);
                assert!(text.contains("folder"), "{text}");
            }
            // a favorite
            let tree = app.tree.as_mut().unwrap();
            tree.set_places(&[(root.clone(), None)], &[]);
            tree.move_by(-100);
            let rows_before = tree_lines(&app);
            for c in ['*', '_'] {
                press(&mut app, KeyCode::Char(c));
                assert!(app.tree_walk.is_none());
            }
            assert_eq!(tree_lines(&app), rows_before);
        });
    }

    #[test]
    fn underscore_collapses_everything_below_and_a_new_open_shows_one_level() {
        let (_t, mut app, root, _p) = open_walk_tree();
        press(&mut app, KeyCode::Char('*'));
        settle_walk(&mut app);
        press(&mut app, KeyCode::Char('_'));
        let tree = app.tree.as_ref().unwrap();
        assert_eq!(tree.cursor(), root.as_path());
        assert!(!tree.is_expanded(&root));
        assert!(!tree.is_expanded(&root.join("a")));
        assert!(!tree.is_expanded(&root.join("a/a1")));
        press(&mut app, KeyCode::Right);
        settle_tree(&mut app);
        let lines = tree_lines(&app);
        assert!(lines.iter().any(|l| l.ends_with("[+] a")), "{lines:?}");
        let rows = app.tree.as_ref().unwrap().rows();
        assert!(!rows.iter().any(|r| r.name == "a1"), "one level only");
    }

    #[test]
    fn underscore_stops_a_walk_under_it() {
        let (_t, mut app, root, permits) = open_walk_tree();
        permits.set(0);
        press(&mut app, KeyCode::Char('*'));
        assert!(app.tree_walk.is_some());
        press(&mut app, KeyCode::Char('_'));
        assert!(app.tree_walk.is_none(), "the walk root is under the folder");
        permits.set(usize::MAX / 2);
        wait_until("worker ends", || live(&app) == 0);
        app.tick();
        assert!(!app.tree.as_ref().unwrap().is_expanded(&root.join("a")));
    }

    #[test]
    fn a_folder_closed_by_hand_during_the_walk_stays_closed_and_can_be_opened_again() {
        let (_t, mut app, root, permits) = open_walk_tree();
        permits.set(4); // root, a, b, c
        press(&mut app, KeyCode::Char('*'));
        wait_until("first level shown", || {
            app.tick();
            app.tree_walk.as_ref().is_some_and(|w| w.folders >= 4)
        });
        press(&mut app, KeyCode::Down); // a
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("a"));
        press(&mut app, KeyCode::Left); // closes a while the walk runs
        permits.set(usize::MAX / 2);
        settle_walk(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(!tree.is_expanded(&root.join("a")), "did not spring open");
        assert!(!tree.is_expanded(&root.join("a/a1")));
        assert!(tree.is_expanded(&root.join("b")));
        // by hand it still works
        press(&mut app, KeyCode::Right);
        settle_tree(&mut app);
        assert!(app.tree.as_ref().unwrap().is_expanded(&root.join("a")));
        let lines = tree_lines(&app);
        assert!(lines.iter().any(|l| l.ends_with("[+] a1")), "{lines:?}");
    }

    #[test]
    fn a_big_walk_is_applied_a_bounded_amount_per_tick_and_builds_rows_once() {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let names: Vec<String> = (0..1200).map(|i| format!("d{i:04}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let gate = fake_disk(&mut app, &root, &[("", &refs)], &[]);
        alt_f10(&mut app);
        settle_tree(&mut app);
        let n = gate.entered();
        press(&mut app, KeyCode::Char('*'));
        // the worker fills its bounded queue and waits for the UI
        gate.wait_entered(n + 1000);
        let _ = app.tree.as_ref().unwrap().rows();
        let builds = app.tree.as_ref().unwrap().row_builds();
        assert!(app.tick(), "folders were applied");
        let w = app.tree_walk.as_ref().expect("more is waiting");
        assert!(
            w.folders <= TREE_WALK_FOLDERS + crate::tree::WALK_BATCH,
            "{}",
            w.folders
        );
        assert!(w.folders > 0);
        assert_eq!(
            app.tree.as_ref().unwrap().row_builds(),
            builds,
            "applying builds no rows"
        );
        let _ = draw_text(&mut app, 80, 24);
        assert_eq!(app.tree.as_ref().unwrap().row_builds(), builds + 1);
        settle_walk(&mut app);
        assert!(app.tree.as_ref().unwrap().rows().len() > 1200);
    }

    #[test]
    fn a_tick_applies_folders_by_count_even_when_each_listing_goes_out_alone() {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let names: Vec<String> = (0..1500).map(|i| format!("m{i:04}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        // every folder has a child, so the walker sends each listing alone
        let mut spec: Vec<(&str, &[&str])> = vec![("", &refs)];
        spec.extend(refs.iter().map(|n| (*n, &["s"][..])));
        fake_disk(&mut app, &root, &spec, &[]);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('*'));
        std::thread::sleep(Duration::from_millis(300));
        assert!(app.tick());
        let n = app.tree_walk.as_ref().expect("more is waiting").folders;
        assert!(n > 32, "{n} folders in a tick: too few");
        assert!(
            n <= TREE_WALK_FOLDERS + crate::tree::WALK_BATCH,
            "{n}: too many"
        );
        settle_walk(&mut app);
        assert!(app.tree.as_ref().unwrap().rows().len() > 3000);
    }

    #[test]
    fn the_tree_marks_use_nerd_squares_when_icons_are_on() {
        let (_t, mut app, _root, _p) = open_walk_tree();
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("[-]") && !text.contains('\u{f146}'), "{text}");
        app.icons_on = true;
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains('\u{f146}') && !text.contains("[-]"), "{text}");
    }

    // ---- HDIR-165: tree search ----

    const SEARCH_DISK: &[(&str, &[&str])] = &[
        ("", &["alpha", "beta", "gamma", "월간 보고서"]),
        ("alpha", &["a-beta", "a-two"]),
    ];

    fn search_tree(cfg: &str) -> (TempDir, App, PathBuf, Gate) {
        let (t, mut app) = configured(cfg, None);
        let root = app.panels[0].cwd.clone();
        let gate = fake_disk(&mut app, &root, SEARCH_DISK, &[]);
        alt_f10(&mut app);
        settle_tree(&mut app);
        // open alpha so it has rows too
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Up);
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.as_path());
        (t, app, root, gate)
    }

    fn type_keys(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    fn shown(app: &App) -> PathBuf {
        app.tree.as_ref().unwrap().shown()
    }

    #[test]
    fn slash_and_ctrl_f_open_the_search_and_every_key_then_goes_to_the_text() {
        for cfg in ["", "[keys]\npreset = \"vim\"\n"] {
            for opener in [
                (KeyCode::Char('/'), KeyModifiers::NONE),
                (KeyCode::Char('f'), KeyModifiers::CONTROL),
            ] {
                let (_t, mut app, root, _g) = search_tree(cfg);
                press_mods(&mut app, opener.0, opener.1);
                assert!(app.tree.as_ref().unwrap().search_active(), "{cfg:?}");
                let typed = "+-*_/jkgGhl .é한";
                type_keys(&mut app, typed);
                let tree = app.tree.as_ref().unwrap();
                assert_eq!(tree.search_query(), typed, "{cfg:?}");
                assert!(app.tree_walk.is_none(), "`*` was text");
                assert!(tree.is_expanded(&root.join("alpha")), "`-`/`_` were text");
                assert_eq!(tree.cursor(), root.as_path(), "j/k/g/G did not move it");
                press(&mut app, KeyCode::Backspace);
                press(&mut app, KeyCode::Backspace);
                let q = app.tree.as_ref().unwrap().search_query().to_string();
                assert_eq!(
                    q,
                    typed
                        .chars()
                        .take(typed.chars().count() - 2)
                        .collect::<String>()
                );
                press(&mut app, KeyCode::Left);
                press(&mut app, KeyCode::Char('X'));
                let q = app.tree.as_ref().unwrap().search_query().to_string();
                assert!(q.ends_with("X."), "inserted at the caret: {q}");
                press(&mut app, KeyCode::Esc);
                assert!(app.tree.as_ref().is_some_and(|t| !t.search_active()));
            }
        }
    }

    #[test]
    fn typing_finds_next_and_previous_cycle_and_the_count_shows() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app, root, _g) = search_tree("");
            press(&mut app, KeyCode::Char('/'));
            type_keys(&mut app, "BETA");
            assert_eq!(shown(&app), root.join("alpha/a-beta"));
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("/BETA"), "{text}");
            assert!(text.contains("1/2"), "{text}");
            press(&mut app, KeyCode::Down);
            assert_eq!(shown(&app), root.join("beta"));
            assert!(draw_text(&mut app, 80, 24).contains("2/2"));
            press(&mut app, KeyCode::Down);
            assert_eq!(shown(&app), root.join("alpha/a-beta"), "wraps");
            press(&mut app, KeyCode::Up);
            assert_eq!(shown(&app), root.join("beta"), "wraps back");
            // Korean typed composed finds the name stored decomposed
            for _ in 0..4 {
                press(&mut app, KeyCode::Backspace);
            }
            type_keys(&mut app, "보고");
            assert!(crate::pattern::fold_text(&shown(&app).to_string_lossy()).ends_with("보고서"));
        });
    }

    #[test]
    fn enter_ends_the_search_in_place_and_a_second_enter_goes_there() {
        let (_t, mut app, root, _g) = search_tree("");
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "gamma");
        press(&mut app, KeyCode::Enter);
        let tree = app.tree.as_ref().expect("still in the tree");
        assert!(!tree.search_active());
        assert_eq!(tree.cursor(), root.join("gamma"));
        press(&mut app, KeyCode::Enter);
        assert!(app.tree.is_none());
    }

    #[test]
    fn esc_in_the_search_goes_back_and_keeps_the_tree_a_second_esc_closes() {
        let (_t, mut app, root, _g) = search_tree("");
        app.tree.as_mut().unwrap().scroll = 1;
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "gamma");
        assert_eq!(shown(&app), root.join("gamma"));
        press(&mut app, KeyCode::Esc);
        let tree = app.tree.as_ref().expect("the tree stays");
        assert!(!tree.search_active());
        assert_eq!(tree.cursor(), root.as_path());
        assert_eq!(tree.scroll, 1);
        press(&mut app, KeyCode::Esc);
        assert!(app.tree.is_none());
    }

    #[test]
    fn without_a_match_the_cursor_stays_and_the_hint_names_the_key_that_opens_all() {
        let en = |app: &mut App| {
            crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(app, 100, 24))
        };
        let (_t, mut app, root, _g) = search_tree("");
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "한글없음");
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.as_path());
        let text = en(&mut app);
        assert!(text.contains("only opened folders"), "{text}");
        assert!(text.contains("`*`"), "{text}");
        // a remapped key is the one named, an unbound one is not
        let (_t, mut app, _root, _g) = search_tree("[keys.tree]\nexpand_all = [\"F4\"]\n");
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "한글없음");
        let text = en(&mut app);
        assert!(text.contains("`F4`") && !text.contains("`*`"), "{text}");
        let note = crate::tree::no_match_note(&crate::keymap::Keymap::default());
        assert!(!note.contains('`'), "no key to name: {note}");
    }

    #[test]
    fn rows_a_walk_adds_are_searched_without_moving_the_cursor_off_a_match() {
        let (_t, mut app, root, gate) = search_tree("");
        gate.set(0);
        let n = gate.entered();
        press(&mut app, KeyCode::Char('*'));
        gate.wait_entered(n + 1);
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "a-two");
        // alpha was read before: a-two is a row already
        assert_eq!(shown(&app), root.join("alpha/a-two"));
        press(&mut app, KeyCode::Esc);
        // something no row has yet
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "한글없음");
        assert_eq!(app.tree.as_ref().unwrap().search_status(), (0, 0));
        assert_eq!(shown(&app), root, "nothing yet");
        gate.set(usize::MAX / 2);
        // the walk finds nothing named so (the fake disk has none): the
        // cursor stays, and the walk still ends cleanly with the search open
        settle_walk(&mut app);
        assert!(app.tree.as_ref().unwrap().search_active());
        assert_eq!(shown(&app), root);
    }

    #[test]
    fn a_match_found_by_the_walk_takes_the_cursor_only_when_there_was_none() {
        let (t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let gate = fake_disk(
            &mut app,
            &root,
            &[
                ("", &["a", "b"]),
                ("a", &["needle-1"]),
                ("b", &["needle-2"]),
            ],
            &[],
        );
        alt_f10(&mut app);
        settle_tree(&mut app);
        gate.set(2); // root and a
        let n = gate.entered();
        press(&mut app, KeyCode::Char('*'));
        gate.wait_entered(n + 2);
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "needle");
        gate.set(usize::MAX / 2);
        settle_walk(&mut app);
        // the first match is below `a`, found as soon as it showed up, and
        // the later one did not take the cursor from it
        let at = shown(&app);
        assert!(
            at.ends_with("needle-1") || at.ends_with("needle-2"),
            "{at:?}"
        );
        let (pos, total) = app.tree.as_ref().unwrap().search_status();
        assert_eq!((pos > 0, total), (true, 2));
        drop(t);
    }

    #[test]
    fn the_search_line_fits_small_screens_and_a_stopped_tree_closes_on_esc_esc() {
        let (_t, mut app, _root, _g) = search_tree("");
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "한글 입력 확인 ".repeat(8).as_str());
        for (w, h) in [(80, 24), (20, 3), (5, 2), (1, 1), (0, 0)] {
            let _ = draw_text(&mut app, w, h);
        }
    }

    // ---- HDIR-165: whole-disk search ----

    thread_local! {
        static NOW_MS: std::cell::Cell<u64> = const { std::cell::Cell::new(100_000_000) };
    }

    fn fake_now() -> std::time::SystemTime {
        std::time::UNIX_EPOCH + Duration::from_millis(NOW_MS.with(|n| n.get()))
    }

    fn advance(ms: u64) {
        NOW_MS.with(|n| n.set(n.get() + ms));
    }

    fn find_state(app: &App) -> (bool, bool) {
        (app.tree_find.is_some(), app.find_due.is_some())
    }

    /// Tick until a whole-disk search is over.
    fn settle_find(app: &mut App) {
        wait_until("the search is done", || {
            app.tick();
            app.tree_find.as_ref().is_some_and(|f| f.done)
        });
        settle_tree(app);
    }

    const FIND_DISK: &[(&str, &[&str])] = &[
        ("", &["alpha", "beta", "d-only"]),
        ("alpha", &["d-ee", "other"]),
        ("beta", &["x"]),
    ];

    fn find_tree(cfg: &str) -> (TempDir, App, PathBuf, Gate) {
        let (t, mut app) = fixture_suffix("dee-x");
        let cfg = config_with(cfg);
        app.configure(Some(cfg.path().to_path_buf()), None);
        app.clock = fake_now;
        let root = app.panels[0].cwd.clone();
        for (rel, names) in FIND_DISK {
            for n in *names {
                fs::create_dir_all(root.join(rel).join(n)).unwrap();
            }
        }
        let gate = real_disk(&mut app, &root);
        alt_f10(&mut app);
        settle_tree(&mut app);
        (t, app, root, gate)
    }

    #[test]
    fn tab_searches_every_folder_after_a_pause_and_the_cursor_lands_on_the_match() {
        {
            let (_t, mut app, root, _g) = find_tree("");
            press(&mut app, KeyCode::Char('/'));
            press(&mut app, KeyCode::Tab);
            assert_eq!(
                app.tree.as_ref().unwrap().search_scope(),
                crate::tree::Scope::All
            );
            app.tick();
            assert_eq!(
                find_state(&app),
                (false, false),
                "an empty query never walks"
            );
            type_keys(&mut app, "D-EE");
            assert_eq!(find_state(&app), (false, true), "waits for a pause");
            app.tick();
            assert!(app.tree_find.is_none(), "not yet");
            advance(300);
            app.tick();
            assert!(app.tree_find.is_some());
            settle_find(&mut app);
            let tree = app.tree.as_ref().unwrap();
            assert_eq!(tree.cursor(), root.join("alpha/d-ee"));
            assert!(tree.is_expanded(&root.join("alpha")));
            assert_eq!(shown(&app), root.join("alpha/d-ee"));
            let text =
                crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
            assert!(text.contains("[all]") && text.contains("1/1"), "{text}");
            assert!(text.contains("done"), "{text}");
            assert!(text.contains("Tab"), "the hint names the toggle: {text}");
            // the other folders were not added to the tree
            assert!(!app.tree.as_ref().unwrap().is_expanded(&root.join("beta")));
            let rows = app.tree.as_ref().unwrap().rows();
            assert!(
                !rows.iter().any(|r| r.name == "x"),
                "beta's folders stay unseen"
            );
        }
    }

    #[test]
    fn typing_is_debounced_and_a_new_query_cancels_the_old_walk_and_drops_its_late_results() {
        let (_t, mut app, root, gate) = find_tree("");
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        gate.hold(&root.join("beta/x"));
        type_keys(&mut app, "d-");
        advance(300);
        app.tick();
        gate.wait_stuck(1); // walk 1 is in a stat
        assert_eq!(app.tree_find_id, 1);
        type_keys(&mut app, "e"); // "d-e": walk 1 is void
        assert!(app.tree_find.is_none());
        type_keys(&mut app, "e"); // "d-ee", still only one walk will start
        advance(300);
        gate.release();
        wait_until("the first worker ends", || live(&app) == 0);
        app.tick();
        assert_eq!(app.tree_find_id, 2, "typing twice started one walk");
        settle_find(&mut app);
        // `d-only` matched the first query only
        assert_eq!(app.tree.as_ref().unwrap().search_status(), (1, 1));
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("alpha/d-ee"));
    }

    #[test]
    fn esc_cancels_the_walk_and_restores_cursor_and_expansion_and_enter_keeps_the_match() {
        let (_t, mut app, root, gate) = find_tree("");
        let open_before = app.tree.as_ref().unwrap().is_expanded(&root);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "d-ee");
        advance(300);
        app.tick();
        settle_find(&mut app);
        press(&mut app, KeyCode::Esc);
        let tree = app.tree.as_ref().expect("the tree stays");
        assert!(!tree.search_active());
        assert!(app.tree_find.is_none());
        assert_eq!(tree.cursor(), root.as_path());
        assert!(!tree.is_expanded(&root.join("alpha")));
        assert_eq!(tree.is_expanded(&root), open_before);
        // Enter: the match stays and nothing keeps walking
        press(&mut app, KeyCode::Char('/'));
        gate.hold(&root.join("beta/x")); // the search is held there
        type_keys(&mut app, "d-ee");
        advance(300);
        app.tick();
        gate.wait_stuck(1);
        wait_until("the match shows", || {
            app.tick();
            app.tree.as_ref().is_some_and(|t| t.search_status().0 == 1)
        });
        assert!(
            app.tree_find.as_ref().is_some_and(|f| !f.done),
            "still walking"
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.join("alpha/d-ee"));
        assert!(app.tree_find.is_none() && app.find_due.is_none());
        assert!(!app.tree.as_ref().unwrap().search_active());
        gate.release();
        wait_until("worker ends", || live(&app) == 0);
        // closing the tree stops everything too
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "d-ee");
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Esc);
        assert!(app.tree.is_none() && app.tree_find.is_none() && app.find_due.is_none());
    }

    #[test]
    fn a_search_stuck_on_a_dead_mount_blocks_nothing_and_shares_the_walker_limit() {
        let (_t, mut app, root, gate) = find_tree("");
        gate.hold(&root.join("beta/x")); // a dead mount: both stick on it
        press(&mut app, KeyCode::Char('*'));
        gate.wait_stuck(1);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "d-ee");
        advance(300);
        app.tick();
        gate.wait_stuck(2);
        assert_eq!(live(&app), 2);
        press(&mut app, KeyCode::Esc); // returns at once
        assert!(app.tree_find.is_none());
        // both workers are still alive, so a new walk of either kind waits
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "d-ee");
        advance(300);
        app.tick();
        assert!(app.tree_find.is_none(), "refused: {} alive", live(&app));
        assert!(app.find_due.is_some(), "and tried again later");
        assert!(live(&app) <= 2);
        gate.release();
        wait_until("stuck workers end", || live(&app) == 0);
        advance(300);
        app.tick();
        assert!(app.tree_find.is_some(), "now it starts");
        settle_find(&mut app);
    }

    #[test]
    fn a_search_keeps_at_most_the_cap_and_a_tick_applies_a_bounded_amount() {
        let (_t, mut app) = configured("", None);
        app.clock = fake_now;
        let root = app.panels[0].cwd.clone();
        for i in 0..1500 {
            fs::create_dir(root.join(format!("zq-m{i:04}"))).unwrap();
        }
        let gate = real_disk(&mut app, &root);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "zq-m");
        advance(300);
        // the walkers fill the bounded channel and wait for the UI: their
        // work stops growing (it never reaches the end of the 1500 folders)
        app.tick();
        let mut seen = 0;
        wait_until("the walkers wait for the UI", || {
            std::thread::sleep(Duration::from_millis(100));
            let now = gate.stats();
            let same = now == seen;
            seen = now;
            same && now > 0
        });
        assert!(seen < 1000, "after {seen} folders of 1500: not held up");
        assert!(!app.tree_find.as_ref().unwrap().done);
        app.tick();
        let (_, total) = app.tree.as_ref().unwrap().search_status();
        assert!(total > 0 && total < 1000, "{total} applied by two ticks");
        settle_find(&mut app);
        assert_eq!(app.tree.as_ref().unwrap().search_status().1, 1000);
        let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
        assert!(text.contains("1000") && text.contains("limit"), "{text}");
        wait_until("the walkers are gone", || live(&app) == 0);
    }

    #[test]
    fn a_search_without_hits_is_never_held_up_by_the_ui() {
        let (_t, mut app) = configured("", None);
        app.clock = fake_now;
        let root = app.panels[0].cwd.clone();
        for i in 0..3000 {
            fs::create_dir(root.join(format!("q{i:04}"))).unwrap();
        }
        real_disk(&mut app, &root);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "zzqq-none");
        advance(300);
        app.tick();
        // the UI does not tick: the walkers go through all of it all the same
        let counts = Arc::clone(&app.tree_find.as_ref().unwrap().counts);
        wait_until("every folder was read", || {
            counts.scanned.load(Ordering::Relaxed) >= 3000
        });
        settle_find(&mut app);
        let scanned = app.tree_find.as_ref().unwrap().scanned;
        assert!(scanned >= 3000, "the counts reach the UI: {scanned}");
        let text = crate::i18n::with_lang(crate::i18n::Lang::En, || draw_text(&mut app, 100, 24));
        assert!(text.contains(&scanned.to_string()), "{text}");
    }

    #[test]
    fn a_search_walks_hidden_folders_only_when_the_panel_shows_them() {
        for hidden in [false, true] {
            let (_t, mut app) = configured("", None);
            app.clock = fake_now;
            app.panels[0].show_hidden = hidden;
            let root = app.panels[0].cwd.clone();
            fs::create_dir(root.join(".zq-hid")).unwrap();
            fs::create_dir(root.join("zq-vis")).unwrap();
            real_disk(&mut app, &root);
            alt_f10(&mut app);
            settle_tree(&mut app);
            press(&mut app, KeyCode::Char('/'));
            press(&mut app, KeyCode::Tab);
            type_keys(&mut app, "zq-");
            advance(300);
            app.tick();
            settle_find(&mut app);
            assert_eq!(
                app.tree.as_ref().unwrap().search_status().1,
                if hidden { 2 } else { 1 }
            );
        }
    }

    #[test]
    fn expand_all_also_enters_the_devices_of_the_start_folders_ancestors() {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        fake_disk(
            &mut app,
            &root,
            &[("", &["vol", "mnt"]), ("vol", &[]), ("mnt", &[])],
            &[],
        );
        let (r, v) = (root.clone(), root.join("mnt"));
        // the ancestors are on device 1, the start folder on 2, `mnt` on 3
        app.tree_device = Arc::new(move |p: &Path| {
            Some(if p.starts_with(&v) {
                3
            } else if p.starts_with(&r) {
                2
            } else {
                1
            })
        });
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Char('*'));
        settle_walk(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert!(
            tree.is_expanded(&root.join("vol")),
            "vol is on the start folder's device"
        );
        assert!(
            !tree.is_expanded(&root.join("mnt")),
            "mnt is on none of theirs"
        );
    }

    // ---- review fixes ----

    #[test]
    fn esc_keeps_what_an_expand_all_opened_while_the_search_had_landed() {
        let (_t, mut app, root, _g) = find_tree("");
        let hold = Arc::new(AtomicBool::new(true));
        let h = Arc::clone(&hold);
        let disk: std::collections::HashMap<PathBuf, Vec<crate::tree::Sub>> = FIND_DISK
            .iter()
            .map(|(rel, names)| {
                let dir = if rel.is_empty() {
                    root.clone()
                } else {
                    root.join(rel)
                };
                let subs = names
                    .iter()
                    .map(|n| crate::tree::Sub {
                        name: n.to_string(),
                        path: dir.join(n),
                        link: false,
                    })
                    .collect();
                (dir, subs)
            })
            .collect();
        app.tree_reader = Arc::new(move |p: &Path, _| {
            // only the expand-all worker waits: the search and the tree's
            // own reads go on
            let me = std::thread::current();
            if me.name() == Some("hdir-tree-walk") {
                let start = Instant::now();
                while h.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(disk.get(p).cloned().unwrap_or_default())
        });
        press(&mut app, KeyCode::Char('*'));
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "d-ee");
        advance(300);
        app.tick();
        wait_until("the match is shown", || {
            app.tick();
            app.tree.as_ref().is_some_and(|t| t.search_status().0 == 1)
        });
        assert!(app.tree.as_ref().unwrap().is_expanded(&root.join("alpha")));
        hold.store(false, Ordering::SeqCst);
        settle_walk(&mut app);
        press(&mut app, KeyCode::Esc);
        let tree = app.tree.as_ref().unwrap();
        assert!(
            tree.is_expanded(&root.join("beta")),
            "what `*` opened stays"
        );
        assert!(tree.is_expanded(&root.join("alpha")), "`*` read it too");
        assert_eq!(tree.cursor(), root.as_path());
    }

    #[test]
    fn expand_all_hands_its_listings_over_a_bounded_queue_and_a_dropped_receiver_frees_the_worker()
    {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let names: Vec<String> = (0..4000).map(|i| format!("m{i:04}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut spec: Vec<(&str, &[&str])> = vec![("", &refs)];
        spec.extend(refs.iter().map(|n| (*n, &["s"][..])));
        let gate = fake_disk(&mut app, &root, &spec, &[]);
        alt_f10(&mut app);
        settle_tree(&mut app);
        let n = gate.entered();
        press(&mut app, KeyCode::Char('*'));
        gate.wait_entered(n + 100);
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            gate.entered() < n + 2000,
            "the worker waits for the UI: {} reads",
            gate.entered() - n
        );
        assert_eq!(live(&app), 1);
        press(&mut app, KeyCode::Esc); // drops the receiver
        wait_until("the blocked worker is freed", || live(&app) == 0);
    }

    #[test]
    fn a_walk_whose_worker_panicked_is_reported_as_stopped_not_finished() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app) = fixture();
            let root = app.panels[0].cwd.clone();
            let r = root.clone();
            app.tree_reader = Arc::new(move |p: &Path, _| {
                if p == r.join("boom") {
                    panic!("the reader broke");
                }
                Ok(if p == r {
                    vec![crate::tree::Sub {
                        name: "boom".into(),
                        path: r.join("boom"),
                        link: false,
                    }]
                } else {
                    Vec::new()
                })
            });
            app.tree_device = Arc::new(|_| None);
            alt_f10(&mut app);
            settle_tree(&mut app);
            press(&mut app, KeyCode::Char('*'));
            wait_until("the walk is over", || {
                app.tick();
                app.tree_walk.is_none()
            });
            let text = draw_text(&mut app, 100, 24);
            assert!(!text.contains("Expanded"), "{text}");
            assert!(text.contains("unexpectedly"), "{text}");
            // the same for a search: a thread of its walk panics
            let r = root.clone();
            app.tree_device = Arc::new(move |p: &Path| {
                if p.parent() == Some(r.as_path()) {
                    panic!("the stat broke");
                }
                Some(1)
            });
            press(&mut app, KeyCode::Char('/'));
            press(&mut app, KeyCode::Tab);
            app.clock = fake_now;
            type_keys(&mut app, "q-");
            advance(300);
            app.tick();
            wait_until("the search is over", || {
                app.tick();
                app.tree_find.as_ref().is_some_and(|f| f.done)
            });
            let text = draw_text(&mut app, 100, 24);
            assert!(text.contains("stopped") && !text.contains("done"), "{text}");
            assert!(!text.contains("No folder matches"), "{text}");
            assert!(text.contains("ended unexpectedly"), "{text}");
        });
    }

    #[test]
    fn enter_before_any_result_keeps_the_search_open_and_starts_the_walk_at_once() {
        let (_t, mut app, root, _g) = find_tree("");
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "d-ee");
        assert!(app.find_due.is_some() && app.tree_find.is_none());
        press(&mut app, KeyCode::Enter);
        assert!(
            app.tree.as_ref().unwrap().search_active(),
            "still searching"
        );
        assert!(
            app.tree_find.is_some() && app.find_due.is_none(),
            "no more waiting"
        );
        settle_find(&mut app);
        // with a result, Enter keeps it
        press(&mut app, KeyCode::Enter);
        let tree = app.tree.as_ref().unwrap();
        assert!(!tree.search_active());
        assert_eq!(tree.cursor(), root.join("alpha/d-ee"));
        // a search that found nothing and is over just ends
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "zz-");
        advance(300);
        app.tick();
        settle_find(&mut app);
        press(&mut app, KeyCode::Enter);
        assert!(!app.tree.as_ref().unwrap().search_active());
    }

    #[test]
    fn a_clock_that_went_backwards_does_not_hold_the_search_back() {
        let (_t, mut app, _root, _g) = find_tree("");
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "d-ee");
        advance(300);
        NOW_MS.with(|n| n.set(n.get() - 3_600_000)); // the wall clock was set back
        app.tick();
        assert!(app.tree_find.is_some(), "treated as elapsed");
        settle_find(&mut app);
    }

    #[test]
    fn a_search_waiting_for_a_worker_reports_a_change_once() {
        let (_t, mut app, root, gate) = find_tree("");
        gate.hold(&root.join("beta/x"));
        press(&mut app, KeyCode::Char('*'));
        gate.wait_stuck(1);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Tab);
        type_keys(&mut app, "d-ee");
        advance(300);
        app.tick();
        gate.wait_stuck(2);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "d-ee");
        advance(300);
        assert!(app.tick_find(), "the first refusal changes the screen");
        assert!(!app.tick_find(), "then nothing changes while it waits");
        assert!(!app.tick_find());
        gate.release();
        wait_until("workers end", || live(&app) == 0);
    }

    #[test]
    fn the_no_match_note_shows_whole_at_80_columns_in_both_languages() {
        let (_t, mut app, _root, _g) = search_tree("");
        press(&mut app, KeyCode::Char('/'));
        type_keys(&mut app, "한글없음");
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let text = crate::i18n::with_lang(lang, || draw_text(&mut app, 80, 24));
            assert!(
                text.contains("`*`") && text.contains("Tab"),
                "{lang:?}\n{text}"
            );
        }
    }

    #[test]
    fn ctrl_s_picks_how_the_panel_is_sorted_and_again_reverses() {
        use crate::panel::{Sort, SortKey};
        let (t, mut app) = fixture();
        fs::write(t.path().join("big.bin"), "x".repeat(100)).unwrap();
        fs::write(t.path().join("mid.txt"), "x".repeat(10)).unwrap();
        app.panels[0].reload();
        let files = |app: &App| -> Vec<String> {
            app.panels[0]
                .entries
                .iter()
                .filter(|e| e.kind == EntryKind::File)
                .map(|e| e.name.clone())
                .collect()
        };
        assert_eq!(files(&app), ["big.bin", "f.txt", "mid.txt"]);
        press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        let text = draw_text(&mut app, 80, 24);
        assert!(text.contains("크기") || text.contains("Size"), "{text}");
        // items: name, extension, size, time
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.menu.is_none());
        assert_eq!(
            app.panels[0].sort,
            Sort {
                key: SortKey::Size,
                reverse: false
            }
        );
        assert_eq!(files(&app), ["big.bin", "mid.txt", "f.txt"]);
        let title = draw_text(&mut app, 80, 24);
        assert!(
            title.contains("크기↓") || title.contains("Size↓"),
            "{title}"
        );
        // the same choice again turns it round; the menu opens on it
        press_mods(&mut app, KeyCode::Char('s'), KeyModifiers::CONTROL);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.panels[0].sort,
            Sort {
                key: SortKey::Size,
                reverse: true
            }
        );
        assert_eq!(files(&app), ["f.txt", "mid.txt", "big.bin"]);
        // the other panel keeps its own order
        assert_eq!(app.panels[1].sort, Sort::default());
        // and a new folder comes in that order (sorted on the loader)
        fs::write(t.path().join("adir/a.big"), "x".repeat(50)).unwrap();
        cursor_to(&mut app, "adir");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(
            app.panels[0].sort,
            Sort {
                key: SortKey::Size,
                reverse: true
            }
        );
        assert_eq!(files(&app), ["inner.txt", "a.big"], "smallest first");
    }

    mod multi_rename {
        use super::*;
        use crate::rename_view::{FIND, REPLACE};

        /// `.., adir, bdir, a.txt, b c.txt, 한글 파일.txt`
        fn rename_app() -> (TempDir, App) {
            let (t, mut app) = fixture();
            for (n, body) in [("a.txt", "A"), ("b c.txt", "B"), ("한글 파일.txt", "K")] {
                fs::write(t.path().join(n), body).unwrap();
            }
            app.panels[0].reload();
            (t, app)
        }

        fn ctrl_r(app: &mut App) {
            press_mods(app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        }

        fn select(app: &mut App, names: &[&str]) {
            for n in names {
                cursor_to(app, n);
                press(app, KeyCode::Char(' '));
            }
        }

        fn set_field(app: &mut App, i: usize, text: &str) {
            app.rename.as_mut().unwrap().focus = i;
            press_mods(app, KeyCode::Char('u'), KeyModifiers::CONTROL);
            type_str(app, text);
        }

        fn shown(app: &App) -> Vec<String> {
            app.panels[0]
                .entries
                .iter()
                .map(|e| e.name.clone())
                .collect()
        }

        /// Ctrl+R, a template, Enter, and wait until the panel shows the result.
        fn rename_all(app: &mut App, template: &str) {
            ctrl_r(app);
            set_field(app, 0, template);
            press(app, KeyCode::Enter);
            settle_task(app);
            settle(app);
        }

        #[test]
        fn it_opens_on_the_selection_in_panel_order() {
            let (_t, mut app) = rename_app();
            // selected in the opposite order of the panel
            select(&mut app, &["한글 파일.txt", "a.txt", "adir"]);
            ctrl_r(&mut app);
            let f = app.rename.as_ref().expect("form");
            let olds: Vec<&str> = f.plan.rows.iter().map(|r| r.old.as_str()).collect();
            assert_eq!(olds, ["adir", "a.txt", "한글 파일.txt"]);
            assert_eq!(f.panel, 0);
        }

        #[test]
        fn without_a_selection_it_takes_the_cursor_entry_and_never_the_parent_row() {
            let (_t, mut app) = rename_app();
            ctrl_r(&mut app);
            assert!(app.rename.is_none(), "the cursor is on ..");
            assert!(app.status.is_some());
            cursor_to(&mut app, "b c.txt");
            press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::ALT);
            let f = app.rename.as_ref().expect("Alt+R opens it too");
            assert_eq!(f.plan.rows.len(), 1);
            assert_eq!(f.plan.rows[0].old, "b c.txt");
        }

        #[test]
        fn the_preview_shows_old_arrow_new_on_every_keystroke() {
            let (_t, mut app) = rename_app();
            select(&mut app, &["a.txt", "b c.txt", "한글 파일.txt"]);
            ctrl_r(&mut app);
            set_field(&mut app, 0, "pic_[C].[E]");
            let text = draw_text(&mut app, 80, 20);
            assert!(text.contains("a.txt → pic_1.txt"), "{text}");
            assert!(text.contains("b c.txt → pic_2.txt"), "{text}");
            assert!(text.contains("한글 파일.txt → pic_3.txt"), "{text}");
            press(&mut app, KeyCode::Backspace);
            let text = draw_text(&mut app, 80, 20);
            assert!(text.contains("a.txt → pic_1.[E"), "{text}");
        }

        #[test]
        fn find_and_replace_fields_change_the_preview() {
            let (_t, mut app) = rename_app();
            select(&mut app, &["b c.txt"]);
            ctrl_r(&mut app);
            set_field(&mut app, FIND, " ");
            set_field(&mut app, REPLACE, "_");
            let text = draw_text(&mut app, 80, 20);
            assert!(text.contains("b c.txt → b_c.txt"), "{text}");
        }

        #[test]
        fn a_conflict_blocks_enter() {
            let (t, mut app) = rename_app();
            select(&mut app, &["a.txt", "b c.txt"]);
            ctrl_r(&mut app);
            set_field(&mut app, 0, "same.[E]");
            press(&mut app, KeyCode::Enter);
            assert!(app.rename.is_some(), "still open");
            assert!(app.task.is_none());
            assert!(t.path().join("a.txt").exists() && t.path().join("b c.txt").exists());
            let text = draw_text(&mut app, 80, 20);
            assert!(text.contains("✗"), "{text}");
        }

        #[test]
        fn a_name_taken_by_an_entry_outside_the_selection_blocks_enter() {
            let (t, mut app) = rename_app();
            select(&mut app, &["a.txt"]);
            ctrl_r(&mut app);
            set_field(&mut app, 0, "b c.txt");
            press(&mut app, KeyCode::Enter);
            assert!(app.rename.is_some() && app.task.is_none());
            assert_eq!(fs::read_to_string(t.path().join("b c.txt")).unwrap(), "B");
        }

        #[test]
        fn enter_applies_off_the_ui_thread_and_the_panel_shows_the_new_names() {
            let (t, mut app) = rename_app();
            select(&mut app, &["a.txt", "b c.txt"]);
            cursor_to(&mut app, "b c.txt");
            ctrl_r(&mut app);
            set_field(&mut app, 0, "n[C].[E]");
            press(&mut app, KeyCode::Enter);
            assert!(app.rename.is_none(), "the form closed");
            assert!(app.task.is_some(), "a worker runs it");
            settle_task(&mut app);
            settle(&mut app);
            assert_eq!(
                shown(&app),
                [
                    "..",
                    "adir",
                    "bdir",
                    "f.txt",
                    "n1.txt",
                    "n2.txt",
                    "한글 파일.txt"
                ]
            );
            assert_eq!(fs::read_to_string(t.path().join("n1.txt")).unwrap(), "A");
            assert_eq!(fs::read_to_string(t.path().join("n2.txt")).unwrap(), "B");
            assert!(!t.path().join("a.txt").exists());
            // the cursor follows the renamed current item
            assert_eq!(name_at(&app, 0), "n2.txt");
            // the selection follows too
            let mut sel: Vec<String> = app.panels[0]
                .selected
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            sel.sort();
            assert_eq!(sel, ["n1.txt", "n2.txt"]);
            assert!(app.status.as_deref().is_some_and(|s| s.contains('2')));
        }

        #[test]
        fn folders_are_renamed_too_and_one_ctrl_z_undoes_the_whole_batch() {
            let (t, mut app) = rename_app();
            select(&mut app, &["adir", "a.txt", "bdir"]);
            rename_all(&mut app, "x[C]");
            assert_eq!(
                shown(&app),
                ["..", "x1", "x2", "b c.txt", "f.txt", "x3", "한글 파일.txt"]
            );
            assert!(t.path().join("x1/inner.txt").exists());
            assert_eq!(app.undo.len(), 1, "one undo step");
            press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
            settle_task(&mut app);
            settle(&mut app);
            assert_eq!(
                shown(&app),
                [
                    "..",
                    "adir",
                    "bdir",
                    "a.txt",
                    "b c.txt",
                    "f.txt",
                    "한글 파일.txt"
                ]
            );
            assert!(t.path().join("adir/inner.txt").exists());
            assert!(app.undo.is_empty());
        }

        #[test]
        fn a_chain_of_names_is_applied_in_a_safe_order() {
            // 1 -> 2 while 2 -> 3: the end has to move first
            let (t, mut app) = rename_app();
            fs::write(t.path().join("1"), "one").unwrap();
            fs::write(t.path().join("2"), "two").unwrap();
            app.panels[0].reload();
            select(&mut app, &["1", "2"]);
            ctrl_r(&mut app);
            set_field(&mut app, 0, "[C]");
            // start at 2: 1 -> 2 and 2 -> 3 (a chain)
            app.rename.as_mut().unwrap().focus = crate::rename_view::START;
            press_mods(&mut app, KeyCode::Char('u'), KeyModifiers::CONTROL);
            type_str(&mut app, "2");
            press(&mut app, KeyCode::Enter);
            settle_task(&mut app);
            settle(&mut app);
            assert_eq!(fs::read_to_string(t.path().join("2")).unwrap(), "one");
            assert_eq!(fs::read_to_string(t.path().join("3")).unwrap(), "two");
            assert!(!t.path().join("1").exists());
            let mut sel: Vec<String> = app.panels[0]
                .selected
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            sel.sort();
            assert_eq!(sel, ["2", "3"], "the selection follows the chain");
        }

        #[test]
        fn a_failing_rename_rolls_back_and_says_so() {
            let (t, mut app) = rename_app();
            // a hidden file the listing does not show is in the way of the second
            fs::write(t.path().join(".2"), "H").unwrap();
            app.panels[0].reload();
            select(&mut app, &["a.txt", "b c.txt"]);
            ctrl_r(&mut app);
            set_field(&mut app, 0, ".[C]");
            assert!(
                app.rename.as_ref().unwrap().plan.ready(),
                "the form cannot see .2"
            );
            press(&mut app, KeyCode::Enter);
            settle_task(&mut app);
            settle(&mut app);
            assert!(app.status.as_deref().is_some_and(|s| s.contains("오류")));
            assert!(
                t.path().join("a.txt").exists(),
                "the first rename was put back"
            );
            assert!(t.path().join("b c.txt").exists());
            assert!(!t.path().join(".1").exists());
            assert_eq!(fs::read_to_string(t.path().join(".2")).unwrap(), "H");
            assert!(app.undo.is_empty(), "nothing to undo");
        }

        #[test]
        fn a_failed_rollback_opens_a_dialog_listing_what_is_left() {
            use crate::rename::BatchError;
            let (_t, mut app) = rename_app();
            let e = BatchError {
                message: "boom · left: x (y)".into(),
                cause: "boom".into(),
                rolled_back: false,
                stranded: vec![
                    (".hdir-rename-a 한글.1.tmp".into(), "a 한글".into()),
                    ("x".into(), "y".into()),
                ],
            };
            app.task = Some(BgTask {
                rx: {
                    let (tx, rx) = std::sync::mpsc::channel();
                    tx.send(BgResult::MultiRename(Err(e))).unwrap();
                    rx
                },
                kind: BgKind::MultiRename {
                    panel: 0,
                    dir: app.panels[0].cwd.clone(),
                    pairs: vec![("a".into(), "b".into())],
                    focus: None,
                },
            });
            settle_task(&mut app);
            let (dlg, _) = app.dialog.as_ref().expect("a dialog that cannot be missed");
            let Dialog::Confirm { message, .. } = dlg else {
                panic!("{dlg:?}");
            };
            let all = message.join("\n");
            assert!(
                all.contains(".hdir-rename-a 한글.1.tmp") && all.contains("a 한글"),
                "{all}"
            );
            assert!(all.contains("x") && all.contains("boom"), "{all}");
            assert_eq!(all.matches("boom").count(), 1, "the bare error: {all}");
            assert!(app.undo.is_empty());
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_none());
        }

        fn failed_batch_task(app: &mut App) {
            use crate::rename::BatchError;
            let e = BatchError {
                message: "boom · left".into(),
                cause: "boom".into(),
                rolled_back: false,
                stranded: vec![("t".into(), "o".into())],
            };
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(BgResult::MultiRename(Err(e))).unwrap();
            app.task = Some(BgTask {
                rx,
                kind: BgKind::MultiRename {
                    panel: 0,
                    dir: app.panels[0].cwd.clone(),
                    pairs: vec![],
                    focus: None,
                },
            });
        }

        #[test]
        fn an_open_dialog_is_not_replaced_by_the_failure_notice() {
            let (_t, mut app) = rename_app();
            app.dialog = Some((
                Dialog::confirm("other", vec!["keep me".into()]),
                PendingAction::Notice,
            ));
            failed_batch_task(&mut app);
            settle_task(&mut app);
            let (Dialog::Confirm { title, .. }, _) = app.dialog.as_ref().unwrap() else {
                panic!()
            };
            assert_eq!(title, "other");
            let status = app.status.as_deref().unwrap();
            assert!(status.contains("o") && status.contains("t"), "{status}");
        }

        #[test]
        fn a_stranded_undo_opens_the_same_dialog() {
            let (_t, mut app) = rename_app();
            app.undo_runner = Arc::new(|_| crate::undo::UndoApplied {
                message: Err("Cannot undo: boom".into()),
                retry: None,
                stranded: vec![(".hdir-rename-a.1.tmp".into(), "a".into())],
            });
            app.undo.push(UndoOp::BatchRename {
                dir: app.panels[0].cwd.clone(),
                pairs: vec![("a".into(), "b".into())],
            });
            press_mods(&mut app, KeyCode::Char('z'), KeyModifiers::CONTROL);
            settle_task(&mut app);
            let (Dialog::Confirm { message, .. }, PendingAction::Notice) =
                app.dialog.as_ref().expect("dialog")
            else {
                panic!()
            };
            let all = message.join("\n");
            assert!(
                all.contains(".hdir-rename-a.1.tmp → a") && all.contains("boom"),
                "{all}"
            );
            assert!(app.undo.is_empty());
        }

        #[test]
        fn a_clean_rollback_needs_no_dialog() {
            use crate::rename::BatchError;
            let (_t, mut app) = rename_app();
            let e = BatchError {
                message: "boom".into(),
                cause: "boom".into(),
                rolled_back: true,
                stranded: Vec::new(),
            };
            app.task = Some(BgTask {
                rx: {
                    let (tx, rx) = std::sync::mpsc::channel();
                    tx.send(BgResult::MultiRename(Err(e))).unwrap();
                    rx
                },
                kind: BgKind::MultiRename {
                    panel: 0,
                    dir: app.panels[0].cwd.clone(),
                    pairs: vec![],
                    focus: None,
                },
            });
            settle_task(&mut app);
            assert!(app.dialog.is_none());
            assert!(app.status.as_deref().is_some_and(|s| s.contains("boom")));
        }

        #[test]
        fn esc_closes_without_touching_anything() {
            let (t, mut app) = rename_app();
            select(&mut app, &["a.txt"]);
            ctrl_r(&mut app);
            set_field(&mut app, 0, "zzz");
            press(&mut app, KeyCode::Esc);
            assert!(app.rename.is_none() && app.task.is_none());
            assert!(t.path().join("a.txt").exists());
            assert!(
                app.panels[0]
                    .selected
                    .contains(std::ffi::OsStr::new("a.txt"))
            );
            assert!(app.undo.is_empty());
        }

        #[test]
        fn keys_do_not_reach_the_panel_while_the_form_is_open() {
            let (_t, mut app) = rename_app();
            select(&mut app, &["a.txt"]);
            let before = app.panels[0].cursor;
            ctrl_r(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Char('q'));
            assert!(app.running && app.dialog.is_none());
            assert_eq!(app.panels[0].cursor, before);
            assert_eq!(app.rename.as_ref().unwrap().fields[0].value, "[N].[E]q");
        }

        #[test]
        fn it_waits_while_another_operation_runs() {
            let (_t, mut app) = rename_app();
            select(&mut app, &["a.txt"]);
            ctrl_r(&mut app);
            set_field(&mut app, 0, "z.[E]");
            let (_tx, rx) = std::sync::mpsc::channel();
            app.task = Some(BgTask {
                rx,
                kind: BgKind::OpenOsTrash,
            });
            press(&mut app, KeyCode::Enter);
            assert!(app.rename.is_some(), "the form stays so nothing is lost");
            assert!(app.status.is_some());
        }

        #[test]
        fn it_is_in_the_menu_and_the_help() {
            let (_t, mut app) = rename_app();
            app.open_main_menu();
            let items = menu_items(&app);
            assert_eq!(items.len(), MENU_JOBS + 1);
            assert!(items[MENU_RENAME].contains("Ctrl+R"), "{items:?}");
            select(&mut app, &["a.txt"]);
            app.open_main_menu();
            for _ in 0..MENU_RENAME {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(app.rename.is_some());
            press(&mut app, KeyCode::Esc);
            let help = crate::screen::help_lines(&app.settings.keymap).join("\n");
            assert!(
                help.contains("Ctrl+R") && help.contains("이름 일괄 변경"),
                "{help}"
            );
        }

        #[test]
        fn a_trailing_name_with_a_dot_and_dotfiles_keep_their_names_under_the_default_template() {
            let (t, mut app) = rename_app();
            fs::write(t.path().join(".bashrc"), "x").unwrap();
            fs::write(t.path().join("README"), "x").unwrap();
            press(&mut app, KeyCode::Char('.'));
            settle(&mut app);
            select(&mut app, &[".bashrc", "README"]);
            ctrl_r(&mut app);
            let f = app.rename.as_ref().unwrap();
            assert_eq!(f.plan.changes(), 0);
            assert!(f.plan.rows.iter().all(|r| r.problem.is_none()));
        }
    }

    mod compare {
        use super::*;

        /// Left folder: `.., adir, a b.txt, 한글 파일.txt, it's.txt`; right folder:
        /// `.., sub, other.txt`.
        fn cmp_app() -> (TempDir, TempDir, App) {
            let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            fs::create_dir(l.path().join("adir")).unwrap();
            fs::write(l.path().join("a b.txt"), "one\ntwo\nthree\n").unwrap();
            fs::write(l.path().join("한글 파일.txt"), "하나\n둘\n").unwrap();
            fs::write(l.path().join("it's.txt"), "x\n").unwrap();
            fs::create_dir(r.path().join("sub")).unwrap();
            fs::write(r.path().join("other.txt"), "one\n2\nthree\n").unwrap();
            let app = App::new(l.path().to_path_buf(), r.path().to_path_buf());
            (l, r, app)
        }

        fn ctrl_k(app: &mut App) {
            press_mods(app, KeyCode::Char('k'), KeyModifiers::CONTROL);
        }

        fn select(app: &mut App, names: &[&str]) {
            for n in names {
                cursor_to(app, n);
                press(app, KeyCode::Char(' '));
            }
        }

        fn settle(app: &mut App) {
            let start = Instant::now();
            while app.compare.as_ref().is_some_and(|c| c.running()) {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "compare timed out"
                );
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn exactly_two_selected_files_are_compared_in_listing_order() {
            let (_l, _r, mut app) = cmp_app();
            // selected in reverse order: the listing decides left and right
            select(&mut app, &["한글 파일.txt", "a b.txt"]);
            ctrl_k(&mut app);
            settle(&mut app);
            let c = app.compare.as_ref().expect("opened");
            assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
            assert_eq!(c.right, app.panels[0].cwd.join("한글 파일.txt"));
            assert!(matches!(
                c.state,
                crate::compare_view::State::Done(crate::diff::Outcome::Lines(_))
            ));
        }

        #[test]
        fn without_two_selected_the_cursor_files_of_both_panels_are_compared() {
            let (_l, _r, mut app) = cmp_app();
            pick_pair(&mut app);
            ctrl_k(&mut app);
            settle(&mut app);
            let c = app.compare.as_ref().expect("opened");
            assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
            assert_eq!(c.right, app.panels[1].cwd.join("other.txt"));
            let crate::compare_view::State::Done(crate::diff::Outcome::Lines(d)) = &c.state else {
                panic!("{:?}", c.state);
            };
            assert_eq!(d.hunks, [1]);
        }

        #[test]
        fn the_left_panels_file_stays_on_the_left_when_the_right_panel_is_active() {
            let (_l, _r, mut app) = cmp_app();
            cursor_to(&mut app, "a b.txt");
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "other.txt");
            alt_k(&mut app);
            let c = app.compare.as_ref().expect("Alt+K opens it too");
            assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
            assert_eq!(c.right, app.panels[1].cwd.join("other.txt"));
        }

        /// Cursor on `a b.txt` (left) and `other.txt` (right); left active.
        fn pick_pair(app: &mut App) {
            cursor_to(app, "a b.txt");
            press(app, KeyCode::Tab);
            cursor_to(app, "other.txt");
            press(app, KeyCode::Tab);
        }

        fn alt_k(app: &mut App) {
            press_mods(app, KeyCode::Char('k'), KeyModifiers::ALT);
        }

        #[test]
        fn one_or_three_selected_files_fall_back_to_the_cursor_files() {
            let (_l, _r, mut app) = cmp_app();
            select(&mut app, &["it's.txt"]);
            cursor_to(&mut app, "a b.txt");
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "other.txt");
            press(&mut app, KeyCode::Tab);
            ctrl_k(&mut app);
            let c = app.compare.as_ref().expect("opened");
            assert_eq!(c.left, app.panels[0].cwd.join("a b.txt"));
            assert_eq!(c.right, app.panels[1].cwd.join("other.txt"));
        }

        #[test]
        fn a_folder_or_the_parent_entry_is_a_message_not_a_view() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = cmp_app();
            cursor_to(&mut app, "adir");
            ctrl_k(&mut app);
            assert!(app.compare.is_none());
            assert_eq!(
                app.status.as_deref(),
                Some("Only regular files can be compared")
            );
            app.status = None;
            cursor_to(&mut app, "..");
            ctrl_k(&mut app);
            assert!(app.compare.is_none() && app.status.is_some());
            // the other panel's cursor on a folder
            app.status = None;
            cursor_to(&mut app, "a b.txt");
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "sub");
            press(&mut app, KeyCode::Tab);
            ctrl_k(&mut app);
            assert!(app.compare.is_none() && app.status.is_some());
            // two selected, one a folder
            app.status = None;
            select(&mut app, &["adir", "a b.txt"]);
            ctrl_k(&mut app);
            assert!(app.compare.is_none() && app.status.is_some());
        }

        #[test]
        fn a_stale_selection_is_a_message_not_a_silent_fallback() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = cmp_app();
            pick_pair(&mut app);
            select(&mut app, &["a b.txt"]);
            app.panels[0].selected.insert("gone.txt".into());
            ctrl_k(&mut app);
            assert!(app.compare.is_none());
            assert!(
                app.status
                    .as_deref()
                    .is_some_and(|m| m.contains("no longer listed")),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn a_selected_parent_entry_gets_the_regular_files_message() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = cmp_app();
            select(&mut app, &["a b.txt"]);
            app.panels[0].selected.insert("..".into());
            ctrl_k(&mut app);
            assert!(app.compare.is_none());
            assert_eq!(
                app.status.as_deref(),
                Some("Only regular files can be compared")
            );
        }

        #[test]
        fn closing_stops_the_worker_and_a_new_compare_stops_the_old_one() {
            let (_l, _r, mut app) = cmp_app();
            pick_pair(&mut app);
            ctrl_k(&mut app);
            let first = app.compare.as_ref().unwrap().cancel_flag();
            press(&mut app, KeyCode::Esc);
            assert!(first.load(std::sync::atomic::Ordering::Relaxed));
            ctrl_k(&mut app);
            let second = app.compare.as_ref().unwrap().cancel_flag();
            assert!(!second.load(std::sync::atomic::Ordering::Relaxed));
            app.compare = None;
            assert!(second.load(std::sync::atomic::Ordering::Relaxed));
        }

        #[test]
        fn page_keys_move_by_the_drawn_body_height() {
            let (l, r, mut app) = cmp_app();
            let old: String = (1..=60).map(|i| format!("l{i}\n")).collect();
            fs::write(l.path().join("a b.txt"), &old).unwrap();
            fs::write(r.path().join("other.txt"), old.replace("l30\n", "X\n")).unwrap();
            pick_pair(&mut app);
            ctrl_k(&mut app);
            settle(&mut app);
            let _ = draw_text(&mut app, 100, 12); // 9 body rows
            press(&mut app, KeyCode::PageDown);
            assert_eq!(app.compare.as_ref().unwrap().scroll, 8);
            press(&mut app, KeyCode::PageUp);
            assert_eq!(app.compare.as_ref().unwrap().scroll, 0);
        }

        #[test]
        fn esc_and_q_close_it_even_while_the_diff_runs() {
            let (_l, _r, mut app) = cmp_app();
            pick_pair(&mut app);
            ctrl_k(&mut app);
            assert!(app.compare.is_some());
            press(&mut app, KeyCode::Esc);
            assert!(app.compare.is_none());
            ctrl_k(&mut app);
            settle(&mut app);
            press(&mut app, KeyCode::Char('q'));
            assert!(app.compare.is_none());
            ctrl_k(&mut app);
            press(&mut app, KeyCode::F(10));
            assert!(app.compare.is_none(), "F10 closes the view, not the app");
            assert!(app.running);
            app.tick(); // the late result is ignored
        }

        #[test]
        fn n_p_e_and_the_scroll_keys_drive_the_view() {
            let (l, r, mut app) = cmp_app();
            let old: String = (1..=30).map(|i| format!("l{i}\n")).collect();
            let new = old.replace("l5\n", "X\n").replace("l25\n", "Y\n");
            fs::write(l.path().join("a b.txt"), old).unwrap();
            fs::write(r.path().join("other.txt"), new).unwrap();
            cursor_to(&mut app, "a b.txt");
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "other.txt");
            press(&mut app, KeyCode::Tab);
            ctrl_k(&mut app);
            settle(&mut app);
            press(&mut app, KeyCode::Char('n'));
            assert_eq!(app.compare.as_ref().unwrap().scroll, 4);
            press(&mut app, KeyCode::F(7));
            assert_eq!(app.compare.as_ref().unwrap().scroll, 24);
            press_mods(&mut app, KeyCode::F(7), KeyModifiers::SHIFT);
            assert_eq!(app.compare.as_ref().unwrap().scroll, 4);
            press(&mut app, KeyCode::Char('p'));
            assert_eq!(app.compare.as_ref().unwrap().scroll, 4, "no block before");
            press(&mut app, KeyCode::Home);
            press(&mut app, KeyCode::Down);
            assert_eq!(app.compare.as_ref().unwrap().scroll, 1);
            press(&mut app, KeyCode::End);
            assert_eq!(app.compare.as_ref().unwrap().scroll, 29);
            press(&mut app, KeyCode::PageUp);
            assert!(app.compare.as_ref().unwrap().scroll < 29);
            press(&mut app, KeyCode::Char('e'));
            assert!(app.compare.as_ref().unwrap().hide_equal);
            // other keys do not reach the panels behind
            press(&mut app, KeyCode::Char('z'));
            assert!(app.compare.is_some());
            assert_eq!(app.panels[0].selected.len(), 0);
        }

        #[test]
        fn it_draws_full_screen_and_the_menu_and_help_list_it() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = cmp_app();
            pick_pair(&mut app);
            ctrl_k(&mut app);
            settle(&mut app);
            let text = draw_text(&mut app, 100, 12);
            assert!(text.contains("1 difference"), "{text}");
            assert!(
                text.contains("a b.txt") && text.contains("other.txt"),
                "{text}"
            );
            assert!(text.contains("two") && text.contains("│ 1 one"), "{text}");
            press(&mut app, KeyCode::Esc);
            app.open_main_menu();
            assert_eq!(menu_items(&app).len(), MENU_JOBS + 1);
            assert!(menu_items(&app)[MENU_COMPARE].contains("Ctrl+K"));
            for _ in 0..MENU_COMPARE {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(app.compare.is_some(), "the F9 menu item opens it");
            press(&mut app, KeyCode::Esc);
            let help = crate::screen::help_lines(&app.settings.keymap).join("\n");
            assert!(
                help.contains("Ctrl+K") && help.contains("Compare files"),
                "{help}"
            );
            assert!(help.contains("Next difference"), "{help}");
        }
    }

    mod dircmp_app {
        use super::*;
        use crate::dircmp::{Plan, State as St};
        use std::time::UNIX_EPOCH;

        fn set_mtime(p: &Path, secs: u64) {
            let f = fs::File::options().write(true).open(p).unwrap();
            f.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
                .unwrap();
        }

        fn put(root: &Path, rel: &str, text: &str, secs: u64) {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
            set_mtime(&p, secs);
        }

        /// Left and right folders:
        /// - `only left.txt`, `newdir/deep 한글.txt`: left only
        /// - `only-right.txt`: right only
        /// - `newer.txt`: left newer (NEW / OLD)
        /// - `same.txt`: same
        /// - `differs.txt`: one byte against two, same time
        fn dc_app() -> (TempDir, TempDir, App) {
            let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let t0 = 5_000_000;
            put(l.path(), "only left.txt", "L1", t0);
            put(l.path(), "newdir/deep 한글.txt", "deep", t0);
            put(l.path(), "newer.txt", "NEW", t0 + 100);
            put(r.path(), "newer.txt", "OLD", t0);
            put(l.path(), "same.txt", "S", t0);
            put(r.path(), "same.txt", "S", t0);
            put(l.path(), "differs.txt", "a", t0);
            put(r.path(), "differs.txt", "bb", t0);
            put(r.path(), "only-right.txt", "R1", t0);
            let app = App::new(l.path().to_path_buf(), r.path().to_path_buf());
            (l, r, app)
        }

        fn ctrl_y(app: &mut App) {
            press_mods(app, KeyCode::Char('y'), KeyModifiers::CONTROL);
        }

        fn settle(app: &mut App) {
            let start = Instant::now();
            while app.dircmp.as_ref().is_some_and(|v| v.running()) {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "compare timed out"
                );
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        fn open(app: &mut App) {
            ctrl_y(app);
            settle(app);
            assert!(app.dircmp.is_some(), "opened: {:?}", app.status);
        }

        fn state_of(app: &App, name: &str) -> St {
            let v = app.dircmp.as_ref().unwrap();
            v.rows
                .iter()
                .find(|r| r.rel() == Path::new(name))
                .unwrap_or_else(|| panic!("no row {name}"))
                .state
        }

        fn plan_of(app: &App, name: &str) -> Plan {
            let v = app.dircmp.as_ref().unwrap();
            v.rows
                .iter()
                .find(|r| r.rel() == Path::new(name))
                .unwrap()
                .plan
        }

        fn at(app: &mut App, name: &str) {
            let v = app.dircmp.as_mut().unwrap();
            let vis = v.visible();
            v.cursor = vis
                .iter()
                .position(|&i| v.rows[i].rel() == Path::new(name))
                .unwrap_or_else(|| panic!("{name} not shown"));
        }

        fn wait_entry(app: &mut App, panel: usize, name: &str) {
            let start = Instant::now();
            while !app.panels[panel].entries.iter().any(|e| e.name == name) {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5), "no {name}");
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn ctrl_y_and_alt_y_open_it_with_the_states_of_the_folders() {
            let (_l, _r, mut app) = dc_app();
            open(&mut app);
            assert_eq!(state_of(&app, "only left.txt"), St::OnlyLeft);
            assert_eq!(state_of(&app, "newdir"), St::OnlyLeft);
            assert_eq!(state_of(&app, "only-right.txt"), St::OnlyRight);
            assert_eq!(state_of(&app, "newer.txt"), St::LeftNewer);
            assert_eq!(state_of(&app, "same.txt"), St::Same);
            assert_eq!(state_of(&app, "differs.txt"), St::Differs);
            let v = app.dircmp.as_ref().unwrap();
            // the folders as the panels hold them
            assert_eq!(v.left, app.panels[0].cwd);
            assert_eq!(v.right, app.panels[1].cwd);
            assert_eq!(v.rows.len(), 6, "a one-sided folder is one row");
            press(&mut app, KeyCode::Esc);
            assert!(app.dircmp.is_none());
            press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::ALT);
            assert!(app.dircmp.is_some(), "Alt+Y opens it too");
        }

        #[test]
        fn the_f9_menu_and_help_list_it() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = dc_app();
            app.open_main_menu();
            assert_eq!(menu_items(&app).len(), MENU_JOBS + 1);
            assert!(menu_items(&app)[MENU_DIRCMP].contains("Ctrl+Y"));
            for _ in 0..MENU_DIRCMP {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(app.dircmp.is_some(), "the F9 menu item opens it");
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            let help = crate::screen::help_lines(&app.settings.keymap).join("\n");
            assert!(
                help.contains("Ctrl+Y") && help.contains("Compare folders"),
                "{help}"
            );
            assert!(help.contains("Copy as planned"), "{help}");
        }

        #[test]
        fn arrows_set_the_direction_space_skips_and_equals_clears() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = dc_app();
            open(&mut app);
            at(&mut app, "differs.txt");
            assert_eq!(plan_of(&app, "differs.txt"), Plan::Skip);
            press(&mut app, KeyCode::Right);
            assert_eq!(plan_of(&app, "differs.txt"), Plan::ToRight);
            press(&mut app, KeyCode::Left);
            assert_eq!(plan_of(&app, "differs.txt"), Plan::ToLeft);
            press(&mut app, KeyCode::Char(' '));
            assert_eq!(plan_of(&app, "differs.txt"), Plan::Skip);
            at(&mut app, "only left.txt");
            assert_eq!(plan_of(&app, "only left.txt"), Plan::ToRight);
            press(&mut app, KeyCode::Left);
            assert_eq!(plan_of(&app, "only left.txt"), Plan::ToRight, "no source");
            assert!(app.status.is_some(), "it says why");
            press(&mut app, KeyCode::Char(' '));
            assert_eq!(plan_of(&app, "only left.txt"), Plan::Skip);
            press(&mut app, KeyCode::Char(' '));
            assert_eq!(plan_of(&app, "only left.txt"), Plan::ToRight);
            press(&mut app, KeyCode::Char('='));
            assert_eq!(plan_of(&app, "only left.txt"), Plan::Skip);
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::Delete);
            assert_eq!(plan_of(&app, "only left.txt"), Plan::Skip);
            // the same file: no direction
            at(&mut app, "same.txt");
            press(&mut app, KeyCode::Right);
            assert_eq!(plan_of(&app, "same.txt"), Plan::Skip);
        }

        #[test]
        fn filter_keys_hide_and_show_groups() {
            let (_l, _r, mut app) = dc_app();
            open(&mut app);
            let shown = |a: &App| a.dircmp.as_ref().unwrap().visible().len();
            assert_eq!(shown(&app), 6);
            press(&mut app, KeyCode::Char('3'));
            assert_eq!(shown(&app), 5);
            press(&mut app, KeyCode::Char('1'));
            assert_eq!(shown(&app), 3, "only left: 2 rows");
            press(&mut app, KeyCode::Char('2'));
            press(&mut app, KeyCode::Char('4'));
            press(&mut app, KeyCode::Char('5'));
            assert_eq!(shown(&app), 0);
            press(&mut app, KeyCode::Char('3'));
            assert_eq!(shown(&app), 1);
        }

        #[test]
        fn f5_asks_first_and_apply_copies_both_ways_and_deletes_nothing() {
            let (l, r, mut app) = dc_app();
            open(&mut app);
            press(&mut app, KeyCode::F(5));
            assert!(
                matches!(app.dialog, Some((_, PendingAction::DirApply { .. }))),
                "confirmation first"
            );
            press(&mut app, KeyCode::Esc);
            assert!(app.dialog.is_none() && app.dircmp.is_some());
            assert!(!r.path().join("only left.txt").exists(), "nothing yet");
            press(&mut app, KeyCode::Enter); // Enter applies too
            assert!(matches!(
                app.dialog,
                Some((_, PendingAction::DirApply { .. }))
            ));
            press(&mut app, KeyCode::Enter);
            assert!(app.dircmp.is_none(), "the page closes while it copies");
            assert!(app.job.is_some());
            // newer.txt exists on the right: the normal overwrite question
            wait_dialog(&mut app);
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Choice { message, .. } => {
                    assert!(message[0].contains("newer.txt"), "{message:?}");
                }
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Char('o'));
            wait_job(&mut app);
            let read = |p: PathBuf| fs::read_to_string(p).unwrap();
            assert_eq!(read(r.path().join("only left.txt")), "L1");
            assert_eq!(read(r.path().join("newdir/deep 한글.txt")), "deep");
            assert_eq!(read(r.path().join("newer.txt")), "NEW", "overwritten");
            assert_eq!(read(l.path().join("only-right.txt")), "R1", "right to left");
            // no deletes: every original is still there, differs.txt untouched
            for (root, name, text) in [
                (l.path(), "only left.txt", "L1"),
                (r.path(), "only-right.txt", "R1"),
                (l.path(), "same.txt", "S"),
                (r.path(), "same.txt", "S"),
                (l.path(), "differs.txt", "a"),
                (r.path(), "differs.txt", "bb"),
                (l.path(), "newer.txt", "NEW"),
            ] {
                assert_eq!(read(root.join(name)), text, "{name}");
            }
            // both panels show the new files
            wait_entry(&mut app, 1, "only left.txt");
            wait_entry(&mut app, 0, "only-right.txt");
            // copies keep the times: compared again, what was copied is the same
            open(&mut app);
            for name in [
                "only left.txt",
                "only-right.txt",
                "newer.txt",
                "newdir/deep 한글.txt",
            ] {
                assert_eq!(state_of(&app, name), St::Same, "{name}");
            }
            assert_eq!(state_of(&app, "differs.txt"), St::Differs, "left alone");
        }

        #[test]
        fn the_footer_fits_80_columns_with_a_message_in_both_languages() {
            use crate::i18n::{Lang, with_lang};
            for lang in [Lang::Ko, Lang::En] {
                with_lang(lang, || {
                    let (_l, _r, mut app) = dc_app();
                    open(&mut app);
                    at(&mut app, "only left.txt");
                    press(&mut app, KeyCode::Left); // refused: a message shows
                    assert!(app.status.is_some());
                    let text = draw_text(&mut app, 80, 14);
                    let last = text.lines().last().unwrap();
                    assert!(
                        last.contains("F5") && last.contains("Esc"),
                        "{lang:?}: {last}"
                    );
                });
            }
        }

        #[test]
        fn a_skipped_row_is_not_copied_and_the_overwrite_can_be_refused() {
            let (_l, r, mut app) = dc_app();
            open(&mut app);
            at(&mut app, "newdir");
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            press(&mut app, KeyCode::Char('s')); // skip the overwrite
            wait_job(&mut app);
            assert!(!r.path().join("newdir").exists(), "skipped by the user");
            assert_eq!(
                fs::read_to_string(r.path().join("newer.txt")).unwrap(),
                "OLD",
                "the refusal holds"
            );
            assert!(r.path().join("only left.txt").exists());
        }

        #[test]
        fn nothing_planned_says_so_instead_of_asking() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = dc_app();
            open(&mut app);
            let n = app.dircmp.as_ref().unwrap().rows.len();
            for i in 0..n {
                app.dircmp.as_mut().unwrap().cursor = i;
                press(&mut app, KeyCode::Char('='));
            }
            press(&mut app, KeyCode::F(5));
            assert!(app.dialog.is_none());
            assert!(app.dircmp.is_some());
            assert!(app.status.as_deref().is_some_and(|s| s.contains("Nothing")));
        }

        #[test]
        fn a_running_job_does_not_block_the_apply_it_waits_in_line() {
            let (_l, r, mut app) = dc_app();
            open(&mut app);
            let (_t, h) = {
                let t = tempfile::tempdir().unwrap();
                let h = JobHandle::spawn(JobSpec {
                    kind: JobKind::Copy,
                    sources: vec![],
                    dest_dir: t.path().to_path_buf(),
                });
                (t, h)
            };
            app.job = Some(RunningJob {
                handle: h,
                view: ProgressView::new(JobKind::Copy),
                kind: JobKind::Copy,
                id: 0,
                cancelling: false,
                src_panel: 0,
                src_cwd: PathBuf::new(),
                src_server: None,
            });
            press(&mut app, KeyCode::F(5));
            assert!(matches!(
                app.dialog,
                Some((_, PendingAction::DirApply { .. }))
            ));
            press(&mut app, KeyCode::Enter);
            assert!(app.dircmp.is_none(), "the page closes");
            assert_eq!(app.queue.waiting(), 1, "it waits for the running job");
            assert!(!r.path().join("only left.txt").exists(), "not started yet");
            // when the running job is over the plan runs
            app.job = None;
            app.tick();
            assert!(app.job.is_some());
            assert_eq!(app.queue.waiting(), 0);
            wait_question(&mut app); // newer.txt exists on the right
            press(&mut app, KeyCode::Char('o'));
            wait_job(&mut app);
            assert!(r.path().join("only left.txt").exists());
        }

        #[test]
        fn esc_stops_a_running_compare_then_closes() {
            let (_l, _r, mut app) = dc_app();
            ctrl_y(&mut app);
            app.dircmp.as_mut().unwrap().state = crate::dircmp_view::State::Running;
            let flag = app.dircmp.as_ref().unwrap().cancel_flag();
            press(&mut app, KeyCode::Esc);
            let v = app.dircmp.as_ref().expect("stays for a second Esc");
            assert_eq!(v.state, crate::dircmp_view::State::Cancelled);
            assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
            press(&mut app, KeyCode::Esc);
            assert!(app.dircmp.is_none());
            // q closes a finished one at once, F10 does not quit the app
            open(&mut app);
            press(&mut app, KeyCode::Char('q'));
            assert!(app.dircmp.is_none() && app.running);
            open(&mut app);
            press(&mut app, KeyCode::F(10));
            assert!(app.dircmp.is_none() && app.running);
        }

        #[test]
        fn the_option_keys_compare_again() {
            let (l, r, mut app) = dc_app();
            put(l.path(), "same-size.txt", "aaaa", 5_000_000);
            put(r.path(), "same-size.txt", "aaab", 5_000_000);
            put(l.path(), ".dot", "x", 5_000_000);
            open(&mut app);
            assert_eq!(state_of(&app, "same-size.txt"), St::Same);
            assert!(!app.dircmp.as_ref().unwrap().opts.hidden);
            press(&mut app, KeyCode::Char('c'));
            assert!(app.dircmp.as_ref().unwrap().running(), "compares again");
            settle(&mut app);
            assert_eq!(state_of(&app, "same-size.txt"), St::Differs);
            press(&mut app, KeyCode::Char('.'));
            settle(&mut app);
            assert_eq!(state_of(&app, ".dot"), St::OnlyLeft);
            press(&mut app, KeyCode::Char('s'));
            settle(&mut app);
            let v = app.dircmp.as_ref().unwrap();
            assert!(!v.opts.subdirs);
            assert!(
                v.rows.iter().all(|r| r.rel() != Path::new("newdir")),
                "folders are left out"
            );
        }

        #[test]
        fn it_follows_the_panels_hidden_setting_at_the_start() {
            let (_l, _r, mut app) = dc_app();
            app.panels[app.active].show_hidden = true;
            open(&mut app);
            assert!(app.dircmp.as_ref().unwrap().opts.hidden);
        }

        #[test]
        fn it_draws_full_screen_with_the_hint_and_other_keys_stay_inside() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, _r, mut app) = dc_app();
            open(&mut app);
            let text = draw_text(&mut app, 120, 16);
            assert!(text.contains("Compare folders"), "{text}");
            assert!(
                text.contains("only left.txt") && text.contains("only-right.txt"),
                "{text}"
            );
            assert!(text.contains("never deletes"), "{text}");
            assert!(text.contains("F5"), "the hint names the apply key: {text}");
            press(&mut app, KeyCode::Char('z'));
            press(&mut app, KeyCode::Tab);
            assert!(app.dircmp.is_some());
            assert_eq!(app.active, 0, "the panels behind get no keys");
        }

        #[test]
        fn page_keys_and_home_end_move_the_cursor() {
            let (l, _r, mut app) = dc_app();
            for i in 0..40 {
                put(l.path(), &format!("f{i:02}.txt"), "x", 5_000_000);
            }
            open(&mut app);
            let _ = draw_text(&mut app, 100, 14);
            press(&mut app, KeyCode::PageDown);
            assert!(app.dircmp.as_ref().unwrap().cursor > 1);
            press(&mut app, KeyCode::End);
            let last = app.dircmp.as_ref().unwrap().visible().len() - 1;
            assert_eq!(app.dircmp.as_ref().unwrap().cursor, last);
            press(&mut app, KeyCode::Home);
            assert_eq!(app.dircmp.as_ref().unwrap().cursor, 0);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Up);
            assert_eq!(app.dircmp.as_ref().unwrap().cursor, 0);
        }

        fn confirm_text(app: &App) -> String {
            match &app.dialog.as_ref().expect("a dialog").0 {
                Dialog::Confirm { message, .. } => message.join("\n"),
                d => panic!("{d:?}"),
            }
        }

        #[test]
        fn a_hidden_group_is_not_copied_and_the_dialog_says_so() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (_l, r, mut app) = dc_app();
            open(&mut app);
            press(&mut app, KeyCode::Char('1')); // hide "left only"
            press(&mut app, KeyCode::F(5));
            let text = confirm_text(&app);
            assert!(text.contains("hidden") && text.contains("2"), "{text}");
            assert!(text.contains("grow"), "the size may be more: {text}");
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            press(&mut app, KeyCode::Char('o'));
            wait_job(&mut app);
            assert!(
                !r.path().join("only left.txt").exists(),
                "hidden: not copied"
            );
            assert!(!r.path().join("newdir").exists());
            assert_eq!(
                fs::read_to_string(r.path().join("newer.txt")).unwrap(),
                "NEW",
                "what shows is copied"
            );
        }

        #[test]
        fn a_file_changed_after_the_compare_is_skipped_and_the_result_says_so() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let (l, r, mut app) = dc_app();
            open(&mut app);
            put(l.path(), "newer.txt", "NEWER STILL", 5_000_300);
            fs::remove_file(l.path().join("only left.txt")).unwrap();
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            assert!(
                app.dialog.is_none(),
                "no overwrite question for a skipped row"
            );
            let st = app.status.clone().unwrap();
            assert!(
                st.contains("2") && st.contains("changed since the compare"),
                "{st}"
            );
            assert_eq!(
                fs::read_to_string(r.path().join("newer.txt")).unwrap(),
                "OLD"
            );
            assert_eq!(
                fs::read_to_string(r.path().join("newdir/deep 한글.txt")).unwrap(),
                "deep",
                "the other rows went on"
            );
        }

        #[test]
        fn apply_leaves_the_users_selection_alone() {
            let (_l, _r, mut app) = dc_app();
            app.panels[0].selected.insert("only left.txt".into());
            open(&mut app);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            press(&mut app, KeyCode::Char('o'));
            wait_job(&mut app);
            assert!(app.panels[0].selected.contains(OsStr::new("only left.txt")));
        }

        #[test]
        fn the_same_folder_on_both_panels_is_a_message_not_a_compare() {
            crate::i18n::set_lang(crate::i18n::Lang::En);
            let t = tempfile::tempdir().unwrap();
            let mut app = App::new(t.path().to_path_buf(), t.path().to_path_buf());
            ctrl_y(&mut app);
            settle(&mut app);
            let v = app.dircmp.as_ref().unwrap();
            assert!(
                matches!(v.state, crate::dircmp_view::State::Failed(_)),
                "{:?}",
                v.state
            );
            assert!(v.rows.is_empty());
            press(&mut app, KeyCode::F(5));
            assert!(app.dialog.is_none());
        }

        #[test]
        fn a_failed_job_never_shows_an_empty_error() {
            let r = OpReport::failed("");
            for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
                let s = crate::i18n::with_lang(lang, || job_summary(JobKind::Copy, &r));
                assert!(!s.contains(":  ") && !s.contains(": ("), "{s}");
            }
            let mut ok = OpReport::failed("");
            ok.outcome = OpOutcome::Done;
            ok.changed = 3;
            let s =
                crate::i18n::with_lang(crate::i18n::Lang::En, || job_summary(JobKind::Copy, &ok));
            assert!(s.contains("3 changed since the compare"), "{s}");
        }

        #[test]
        fn closing_stops_the_worker() {
            let (_l, _r, mut app) = dc_app();
            ctrl_y(&mut app);
            let flag = app.dircmp.as_ref().unwrap().cancel_flag();
            app.dircmp = None;
            assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
            app.tick();
        }
    }

    mod copy_path {
        use super::*;
        use crate::clipboard::{ClipEnv, ClipRunner, Encoding, OsCommand};

        #[derive(Default)]
        struct FakeRunner {
            calls: Mutex<Vec<(String, Vec<u8>)>>,
            fail: bool,
        }
        impl ClipRunner for FakeRunner {
            fn run(&self, cmd: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((cmd.program.to_string(), stdin));
                if self.fail {
                    Err("boom".into())
                } else {
                    Ok(())
                }
            }
        }

        fn env(ssh: bool, os: bool, toml: &str) -> (TempDir, TempDir, App, Arc<FakeRunner>) {
            let (t, mut app) = fixture();
            let cfg = config_with(toml);
            app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
            app.clip_env = ClipEnv {
                ssh,
                tmux: false,
                os: os.then_some(OsCommand {
                    program: "fakeclip",
                    args: &[],
                    encoding: Encoding::Utf8,
                    env: &[],
                    unset: &[],
                }),
            };
            let fake = Arc::new(FakeRunner::default());
            app.clip_runner = fake.clone();
            (t, cfg, app, fake)
        }

        fn alt_c(app: &mut App) {
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
        }

        fn wait_calls(f: &FakeRunner) -> Vec<(String, Vec<u8>)> {
            let start = Instant::now();
            loop {
                let c = f.calls.lock().unwrap().clone();
                if !c.is_empty() || start.elapsed() > Duration::from_secs(5) {
                    return c;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// Blocks in `run` until told to go on.
        struct SlowRunner {
            calls: Mutex<usize>,
            go: Mutex<Receiver<()>>,
        }
        impl ClipRunner for SlowRunner {
            fn run(&self, _: &OsCommand, _: Vec<u8>) -> Result<(), String> {
                *self.calls.lock().unwrap() += 1;
                let _ = self.go.lock().unwrap().recv();
                Ok(())
            }
        }

        #[test]
        fn a_second_copy_waits_for_the_running_command() {
            let (_t, _c, mut app, _f) = env(false, true, "");
            let (go, rx) = mpsc::channel();
            let slow = Arc::new(SlowRunner {
                calls: Mutex::new(0),
                go: Mutex::new(rx),
            });
            app.clip_runner = slow.clone();
            cursor_to(&mut app, "f.txt");
            alt_c(&mut app);
            let start = Instant::now();
            while *slow.calls.lock().unwrap() == 0 {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(2));
            }
            // held down: no second process while the first still runs
            alt_c(&mut app);
            alt_c(&mut app);
            assert!(
                app.status.as_deref().unwrap().contains("진행 중"),
                "{:?}",
                app.status
            );
            go.send(()).unwrap();
            let start = Instant::now();
            while app.clip_busy.load(Ordering::SeqCst) {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(*slow.calls.lock().unwrap(), 1);
            // free again
            alt_c(&mut app);
            go.send(()).unwrap();
            let start = Instant::now();
            while *slow.calls.lock().unwrap() < 2 {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn inside_an_archive_there_is_no_real_path_to_copy() {
            assert_eq!(
                archive_block(Action::CopyPath, true, false),
                Some(ArchiveBlock::Unsupported)
            );
            assert_eq!(archive_block(Action::CopyPath, false, true), None);
        }

        fn osc_text(bytes: &[u8]) -> String {
            let s = String::from_utf8(bytes.to_vec()).unwrap();
            let b = s
                .strip_prefix("\x1b]52;c;")
                .unwrap()
                .strip_suffix('\x07')
                .unwrap();
            b.to_string()
        }

        #[test]
        fn the_cursor_entry_goes_to_the_os_command_through_a_worker() {
            let (_t, _c, mut app, fake) = env(false, true, "");
            cursor_to(&mut app, "f.txt");
            alt_c(&mut app);
            let want = format!("{}", app.active_panel().cwd.join("f.txt").display());
            let calls = wait_calls(&fake);
            assert_eq!(calls, vec![("fakeclip".to_string(), want.into_bytes())]);
            assert!(app.take_osc52().is_none());
            assert!(
                app.status.as_deref().unwrap().contains('1'),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn selected_entries_are_joined_by_newlines_and_win_over_the_cursor() {
            let (_t, _c, mut app, fake) = env(false, true, "");
            cursor_to(&mut app, "adir");
            press(&mut app, KeyCode::Char(' '));
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::Char(' '));
            cursor_to(&mut app, "bdir");
            app.handle_key(KeyEvent::new(KeyCode::Insert, KeyModifiers::CONTROL));
            let calls = wait_calls(&fake);
            let r = app.active_panel().cwd.clone();
            let want = format!(
                "{}\n{}",
                r.join("adir").display(),
                r.join("f.txt").display()
            );
            assert_eq!(calls[0].1, want.into_bytes());
            assert!(
                app.status.as_deref().unwrap().contains('2'),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn the_parent_entry_alone_copies_nothing() {
            let (_t, _c, mut app, fake) = env(false, true, "");
            app.active_panel_mut().cursor = 0;
            app.status = None;
            alt_c(&mut app);
            std::thread::sleep(Duration::from_millis(50));
            assert!(fake.calls.lock().unwrap().is_empty());
            assert!(app.take_osc52().is_none());
            assert_eq!(app.status, None);
        }

        #[test]
        fn over_ssh_the_bytes_are_queued_for_the_main_loop_not_run() {
            let (_t, _c, mut app, fake) = env(true, true, "");
            cursor_to(&mut app, "f.txt");
            alt_c(&mut app);
            let bytes = app.take_osc52().expect("queued");
            let want = crate::clipboard::base64(
                app.active_panel()
                    .cwd
                    .join("f.txt")
                    .display()
                    .to_string()
                    .as_bytes(),
            );
            assert_eq!(osc_text(&bytes), want);
            assert!(app.take_osc52().is_none(), "taken once");
            std::thread::sleep(Duration::from_millis(30));
            assert!(fake.calls.lock().unwrap().is_empty());
            assert!(
                app.status.as_deref().unwrap().contains("OSC 52"),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn the_clipboard_setting_picks_the_method() {
            let (_t, _c, mut app, fake) = env(false, true, "clipboard = \"osc52\"\n");
            cursor_to(&mut app, "f.txt");
            alt_c(&mut app);
            assert!(app.take_osc52().is_some());
            assert!(fake.calls.lock().unwrap().is_empty());

            let (_t, _c, mut app, fake) = env(true, true, "clipboard = \"off\"\n");
            cursor_to(&mut app, "f.txt");
            alt_c(&mut app);
            assert!(app.take_osc52().is_none());
            assert_eq!(wait_calls(&fake).len(), 1);
        }

        #[test]
        fn off_without_an_os_command_says_so_and_copies_nothing() {
            let (_t, _c, mut app, fake) = env(false, false, "clipboard = \"off\"\n");
            cursor_to(&mut app, "f.txt");
            alt_c(&mut app);
            assert!(app.take_osc52().is_none());
            std::thread::sleep(Duration::from_millis(30));
            assert!(fake.calls.lock().unwrap().is_empty());
            assert!(
                app.status.as_deref().unwrap().contains("클립보드"),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn a_failing_command_is_reported_on_the_status_line() {
            let (_t, _c, mut app, _f) = env(false, true, "");
            let fake = Arc::new(FakeRunner {
                fail: true,
                ..Default::default()
            });
            app.clip_runner = fake.clone();
            cursor_to(&mut app, "f.txt");
            alt_c(&mut app);
            wait_calls(&fake);
            let start = Instant::now();
            while !app.status.as_deref().is_some_and(|s| s.contains("boom")) {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5), "{:?}", app.status);
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn names_with_control_characters_refuse_the_whole_copy() {
            #[cfg(unix)]
            {
                let (t, _c, mut app, fake) = env(false, true, "");
                fs::write(t.path().join("a\nb"), "x").unwrap();
                app.active_panel_mut().reload();
                cursor_to(&mut app, "adir");
                press(&mut app, KeyCode::Char(' '));
                cursor_to(&mut app, "a\nb");
                press(&mut app, KeyCode::Char(' '));
                alt_c(&mut app);
                std::thread::sleep(Duration::from_millis(30));
                assert!(fake.calls.lock().unwrap().is_empty());
                assert!(app.take_osc52().is_none());
                assert!(
                    app.status.as_deref().unwrap().contains("제어"),
                    "{:?}",
                    app.status
                );
            }
        }

        #[test]
        fn too_much_text_for_osc52_is_refused_not_cut() {
            let (t, _c, mut app, _f) = env(true, false, "");
            let long = "x".repeat(200);
            for i in 0..300 {
                fs::write(t.path().join(format!("{long}{i:04}")), "").unwrap();
            }
            app.active_panel_mut().reload();
            for e in app.active_panel().entries.clone() {
                if e.kind != EntryKind::Parent {
                    app.active_panel_mut().selected.insert(e.os_name.clone());
                }
            }
            app.status = None;
            alt_c(&mut app);
            assert!(app.take_osc52().is_none());
            assert!(
                app.status.as_deref().unwrap().contains("너무"),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn a_remote_panel_copies_the_remote_path_string() {
            let (_t, _c, mut app, _f) = env(true, false, "");
            let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                crate::testutil::ok("")
            }));
            app.panels[0].location = Location::Remote(sess);
            app.panels[0].cwd = PathBuf::from("/srv/한 글");
            app.panels[0].entries = vec![crate::panel::Entry {
                name: "it's.txt".into(),
                os_name: "it's.txt".into(),
                kind: EntryKind::File,
                size: 0,
                modified: None,
                mode: 0,
                hidden: false,
                extra: Default::default(),
            }];
            app.panels[0].cursor = 0;
            alt_c(&mut app);
            let bytes = app.take_osc52().expect("queued");
            assert_eq!(
                osc_text(&bytes),
                crate::clipboard::base64("/srv/한 글/it's.txt".as_bytes())
            );
        }
    }

    mod filter_and_pattern {
        use super::*;

        /// `.., adir, bdir, a.rs, B.RS, c.md, f.txt, 한글 파일.rs`
        fn files_app() -> (TempDir, App) {
            let (t, mut app) = fixture();
            for n in ["a.rs", "B.RS", "c.md", "한글 파일.rs"] {
                fs::write(t.path().join(n), "x").unwrap();
            }
            app.panels[0].reload();
            (t, app)
        }

        fn shown(app: &App) -> Vec<String> {
            app.panels[0]
                .entries
                .iter()
                .map(|e| e.name.clone())
                .collect()
        }

        fn ctrl_f(app: &mut App) {
            press_mods(app, KeyCode::Char('f'), KeyModifiers::CONTROL);
        }

        fn type_text(app: &mut App, text: &str) {
            for c in text.chars() {
                press(app, KeyCode::Char(c));
            }
        }

        #[test]
        fn typing_narrows_the_list_live_and_enter_keeps_it() {
            let (_t, mut app) = files_app();
            ctrl_f(&mut app);
            assert!(app.filter_input.is_some());
            type_text(&mut app, "rs");
            assert_eq!(
                shown(&app),
                ["..", "a.rs", "B.RS", "한글 파일.rs"],
                "folders without rs are gone too"
            );
            press(&mut app, KeyCode::Backspace);
            // `r` alone: adir, bdir and the three .rs files
            assert_eq!(
                shown(&app),
                ["..", "adir", "bdir", "a.rs", "B.RS", "한글 파일.rs"]
            );
        }

        #[test]
        fn enter_closes_the_input_and_keeps_the_filter() {
            let (_t, mut app) = files_app();
            ctrl_f(&mut app);
            type_text(&mut app, "*.md");
            assert_eq!(shown(&app), ["..", "c.md"]);
            press(&mut app, KeyCode::Enter);
            assert!(app.filter_input.is_none());
            assert_eq!(shown(&app), ["..", "c.md"]);
            // keys act on the list again
            press(&mut app, KeyCode::Down);
            assert_eq!(name_at(&app, 0), "c.md");
        }

        #[test]
        fn esc_clears_the_filter_and_restores_the_list() {
            let (_t, mut app) = files_app();
            let full = shown(&app);
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            press(&mut app, KeyCode::Esc);
            assert!(app.filter_input.is_none());
            assert_eq!(app.panels[0].filter(), None);
            assert_eq!(shown(&app), full);
        }

        #[test]
        fn the_filter_key_again_reopens_with_the_current_text() {
            let (_t, mut app) = files_app();
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            press(&mut app, KeyCode::Enter);
            press_mods(&mut app, KeyCode::Char('f'), KeyModifiers::ALT);
            assert_eq!(app.filter_input.as_ref().unwrap().value, "md");
            press(&mut app, KeyCode::Backspace);
            press(&mut app, KeyCode::Backspace);
            assert_eq!(app.panels[0].filter(), None, "empty text = no filter");
            press(&mut app, KeyCode::Enter);
            assert_eq!(shown(&app).len(), 8);
        }

        #[test]
        fn the_title_and_the_input_line_show_the_filter() {
            let (_t, mut app) = files_app();
            ctrl_f(&mut app);
            type_text(&mut app, "rs");
            let text = draw_text(&mut app, 100, 24);
            assert!(
                text.contains("필터: rs") || text.contains("Filter: rs"),
                "input line: {text}"
            );
            assert!(
                text.contains("[필터: rs]") || text.contains("[filter: rs]"),
                "title: {text}"
            );
            press(&mut app, KeyCode::Enter);
            let text = draw_text(&mut app, 100, 24);
            assert!(!text.contains("Filter: rs") && !text.contains("필터: rs "));
            assert!(text.contains("[필터: rs]") || text.contains("[filter: rs]"));
        }

        #[test]
        fn arrow_keys_move_the_cursor_while_typing() {
            let (_t, mut app) = files_app();
            ctrl_f(&mut app);
            type_text(&mut app, "rs");
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            assert_eq!(name_at(&app, 0), "B.RS");
            assert!(app.filter_input.is_some());
        }

        #[test]
        fn entering_a_folder_clears_the_filter_and_a_reload_keeps_it() {
            let (t, mut app) = files_app();
            ctrl_f(&mut app);
            type_text(&mut app, "d");
            press(&mut app, KeyCode::Enter);
            assert_eq!(shown(&app), ["..", "adir", "bdir", "c.md"]);
            fs::create_dir(t.path().join("ddir")).unwrap();
            fs::write(t.path().join("zz.rs"), "x").unwrap();
            app.reload_both();
            settle(&mut app);
            assert_eq!(shown(&app), ["..", "adir", "bdir", "ddir", "c.md"]);
            cursor_to(&mut app, "adir");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            assert_eq!(app.panels[0].filter(), None);
            assert_eq!(shown(&app), ["..", "inner.txt"]);
        }

        fn selected(app: &App) -> Vec<String> {
            let mut v: Vec<String> = app.panels[0]
                .selected
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        }

        #[test]
        fn typing_a_glob_does_not_lose_the_selection_on_the_way() {
            let (t, mut app) = files_app();
            fs::write(t.path().join("d.md"), "x").unwrap();
            app.panels[0].reload();
            for n in ["c.md", "d.md"] {
                cursor_to(&mut app, n);
                press(&mut app, KeyCode::Char(' '));
            }
            ctrl_f(&mut app);
            for (i, c) in "*.md".chars().enumerate() {
                press(&mut app, KeyCode::Char(c));
                assert_eq!(selected(&app), ["c.md", "d.md"], "after {i} chars");
            }
            press(&mut app, KeyCode::Enter);
            assert_eq!(selected(&app), ["c.md", "d.md"]);
        }

        #[test]
        fn esc_keeps_the_selection_and_enter_drops_what_is_hidden() {
            let (_t, mut app) = files_app();
            cursor_to(&mut app, "a.rs");
            press(&mut app, KeyCode::Char(' '));
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            assert_eq!(selected(&app), ["a.rs"], "untouched while typing");
            press(&mut app, KeyCode::Esc);
            assert_eq!(selected(&app), ["a.rs"]);
            assert_eq!(shown(&app).len(), 8);
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            press(&mut app, KeyCode::Enter);
            assert!(selected(&app).is_empty(), "a.rs is not shown: dropped");
        }

        #[test]
        fn a_reload_while_typing_keeps_the_hidden_selection_and_after_enter_prunes() {
            let (_t, mut app) = files_app();
            cursor_to(&mut app, "a.rs");
            press(&mut app, KeyCode::Char(' '));
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            app.panels[0].reload();
            assert_eq!(selected(&app), ["a.rs"]);
            press(&mut app, KeyCode::Enter);
            app.panels[0].selected.insert("a.rs".into());
            app.panels[0].reload();
            assert!(
                selected(&app).is_empty(),
                "a committed filter prunes on reload"
            );
        }

        #[test]
        fn switching_the_active_panel_ends_typing_and_prunes_the_old_panel() {
            let (_t, mut app) = files_app();
            cursor_to(&mut app, "a.rs");
            press(&mut app, KeyCode::Char(' '));
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            assert_eq!(selected(&app), ["a.rs"]);
            // what a finished connect does to the active panel
            app.active = 1;
            app.tick();
            assert!(app.filter_input.is_none());
            assert!(!app.panels[0].editing);
            assert!(selected(&app).is_empty(), "hidden items left the selection");
            app.panels[0].reload();
            assert!(selected(&app).is_empty());
            assert_eq!(
                app.panels[0].filter(),
                Some("md"),
                "the filter itself stays"
            );
        }

        #[test]
        fn the_input_closes_when_its_panel_lands_in_another_folder() {
            let (t, mut app) = files_app();
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            // a load started before Ctrl+F lands on the same panel
            let sub = t.path().join("sub");
            fs::create_dir(&sub).unwrap();
            let to = app.panels[0].cwd.join("sub");
            app.panels[0].set_location(crate::vfs::Location::Local, to);
            app.panels[0].reload();
            app.tick();
            assert!(
                app.filter_input.is_none(),
                "no stale text over the new folder"
            );
            assert_eq!(app.panels[0].filter(), None);
            press(&mut app, KeyCode::Char('x'));
            assert_eq!(app.panels[0].filter(), None, "keys are panel keys again");
        }

        #[test]
        fn a_blank_filter_does_not_wipe_the_selection_on_reload() {
            let (_t, mut app) = files_app();
            cursor_to(&mut app, "a.rs");
            press(&mut app, KeyCode::Char(' '));
            ctrl_f(&mut app);
            press(&mut app, KeyCode::Char(' '));
            app.panels[0].reload();
            assert_eq!(selected(&app), ["a.rs"]);
            press(&mut app, KeyCode::Esc);
            app.panels[0].reload();
            assert_eq!(selected(&app), ["a.rs"]);
        }

        #[test]
        fn a_window_that_opens_meanwhile_gets_the_keys_and_closes_the_input() {
            let (_t, mut app) = files_app();
            cursor_to(&mut app, "a.rs");
            press(&mut app, KeyCode::Char(' '));
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            // e.g. an overwrite question from a running copy
            app.dialog = Some((
                Dialog::input("t", "p", ""),
                PendingAction::SelectPattern { select: true },
            ));
            press(&mut app, KeyCode::Char('x'));
            assert!(app.filter_input.is_none());
            assert_eq!(app.panels[0].filter(), Some("md"), "not edited by the key");
            assert!(matches!(
                app.dialog,
                Some((Dialog::Input { ref value, .. }, _)) if value == "x"
            ));
            assert!(!app.panels[0].editing);
            assert!(selected(&app).is_empty());
        }

        #[test]
        fn plus_selects_by_pattern_minus_unselects_star_inverts() {
            let (_t, mut app) = files_app();
            press(&mut app, KeyCode::Char('+'));
            assert!(matches!(
                app.dialog,
                Some((Dialog::Input { ref value, .. }, PendingAction::SelectPattern { select: true }))
                    if value == "*"
            ));
            // replace the initial `*`
            press(&mut app, KeyCode::Backspace);
            type_text(&mut app, "*.rs");
            press(&mut app, KeyCode::Enter);
            let mut sel: Vec<String> = app.panels[0]
                .selected
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            sel.sort();
            assert_eq!(sel, ["B.RS", "a.rs", "한글 파일.rs"]);
            let text = draw_text(&mut app, 100, 24);
            assert!(
                text.contains("3개 선택") || text.contains("3 selected"),
                "{text}"
            );
            // unselect one with `-`
            press(&mut app, KeyCode::Char('-'));
            press(&mut app, KeyCode::Backspace);
            type_text(&mut app, "b.rs");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.panels[0].selected.len(), 2);
            // `*` swaps files: c.md and f.txt come in, the two others go
            press(&mut app, KeyCode::Char('*'));
            let mut sel: Vec<String> = app.panels[0]
                .selected
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            sel.sort();
            assert_eq!(sel, ["B.RS", "c.md", "f.txt"]);
        }

        #[test]
        fn pattern_dialog_escape_changes_nothing_and_folders_need_a_slash() {
            let (_t, mut app) = files_app();
            press(&mut app, KeyCode::Char('+'));
            press(&mut app, KeyCode::Esc);
            assert!(app.dialog.is_none() && app.panels[0].selected.is_empty());
            press(&mut app, KeyCode::Char('+'));
            press(&mut app, KeyCode::Enter); // `*`
            assert!(
                !app.panels[0]
                    .selected
                    .contains(std::ffi::OsStr::new("adir"))
            );
            press(&mut app, KeyCode::Char('+'));
            press(&mut app, KeyCode::Backspace);
            type_text(&mut app, "a*/");
            press(&mut app, KeyCode::Enter);
            assert!(
                app.panels[0]
                    .selected
                    .contains(std::ffi::OsStr::new("adir"))
            );
        }

        #[test]
        fn delete_after_filtering_leaves_out_what_is_hidden() {
            let (t, mut app) = files_app();
            press(&mut app, KeyCode::Char('+'));
            press(&mut app, KeyCode::Enter); // every file
            assert_eq!(app.panels[0].selected.len(), 5);
            ctrl_f(&mut app);
            type_text(&mut app, "*.md");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.panels[0].selected.len(), 1);
            press(&mut app, KeyCode::F(8));
            let Some((_, PendingAction::Trash { paths })) = &app.dialog else {
                panic!("no trash dialog: {:?}", app.dialog);
            };
            assert_eq!(paths, &[app.panels[0].cwd.join("c.md")]);
            drop(t);
        }

        /// `big.log` 20 MiB, `small.log`, `old.tmp` (10 days old), `new.tmp`
        /// on top of [`files_app`]; sizes by `set_len`, no data written.
        fn rules_app() -> (TempDir, App) {
            let (t, mut app) = files_app();
            let now = std::time::SystemTime::now();
            for (n, size, age) in [
                ("big.log", 20u64 << 20, 60u64),
                ("small.log", 5, 60),
                ("old.tmp", 5, 10 * 86_400),
                ("new.tmp", 5, 60),
            ] {
                let f = fs::File::create(t.path().join(n)).unwrap();
                f.set_len(size).unwrap();
                f.set_modified(now - Duration::from_secs(age)).unwrap();
            }
            app.panels[0].reload();
            (t, app)
        }

        fn run_select(app: &mut App, key: char, rule: &str) {
            press(app, KeyCode::Char(key));
            press(app, KeyCode::Backspace);
            type_text(app, rule);
            press(app, KeyCode::Enter);
        }

        #[test]
        fn plus_with_conditions_selects_by_size_and_age() {
            let (_t, mut app) = rules_app();
            run_select(&mut app, '+', "*.log >10M; *.tmp older:7d");
            assert_eq!(selected(&app), ["big.log", "old.tmp"]);
            let text = draw_text(&mut app, 100, 24);
            assert!(
                text.contains("2개 선택") || text.contains("2 selected"),
                "{text}"
            );
        }

        #[test]
        fn minus_with_conditions_unselects_only_what_matches() {
            let (_t, mut app) = rules_app();
            run_select(&mut app, '+', "*.log;*.tmp");
            assert_eq!(selected(&app).len(), 4);
            run_select(&mut app, '-', ">10M; older:7d");
            assert_eq!(selected(&app), ["new.tmp", "small.log"]);
        }

        #[test]
        fn a_bad_rule_shows_a_message_keeps_the_selection_and_reopens_the_text() {
            let (_t, mut app) = rules_app();
            run_select(&mut app, '+', "c.md");
            run_select(&mut app, '+', "*.log >10Q");
            assert_eq!(selected(&app), ["c.md"]);
            // the dialog is back with what was typed, ready to fix
            assert!(matches!(
                app.dialog,
                Some((Dialog::Input { ref value, .. }, PendingAction::SelectPattern { select: true }))
                    if value == "*.log >10Q"
            ));
            let text = draw_text(&mut app, 100, 24);
            // the status line names the bad word, not just the reopened input
            assert!(
                text.contains("알 수 없음: >10Q") || text.contains("Unknown condition: >10Q"),
                "{text}"
            );
            assert!(
                !text.contains("개 선택") && !text.contains(" selected"),
                "{text}"
            );
            press(&mut app, KeyCode::Backspace);
            type_text(&mut app, "M");
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_none());
            assert_eq!(selected(&app), ["big.log", "c.md"]);
            // `-` keeps its direction when reopened
            run_select(&mut app, '-', "newer:xx");
            assert!(matches!(
                app.dialog,
                Some((_, PendingAction::SelectPattern { select: false }))
            ));
            press(&mut app, KeyCode::Esc);
            assert_eq!(selected(&app), ["big.log", "c.md"]);
        }

        #[test]
        fn the_select_prompt_fits_80_columns() {
            use crate::i18n::{Lang, with_lang};
            for lang in [Lang::Ko, Lang::En] {
                with_lang(lang, || {
                    let (_t, mut app) = rules_app();
                    press(&mut app, KeyCode::Char('+'));
                    let Some((Dialog::Input { prompt, .. }, _)) = &app.dialog else {
                        panic!("no dialog");
                    };
                    let prompt = prompt.clone();
                    let text = draw_text(&mut app, 80, 24);
                    assert!(text.contains(&prompt), "{lang:?} cut: {prompt:?}\n{text}");
                });
            }
        }

        #[test]
        fn enter_on_an_invalid_filter_repeats_the_error_in_the_status() {
            let (_t, mut app) = rules_app();
            ctrl_f(&mut app);
            type_text(&mut app, ">10Q");
            assert!(app.status.is_none(), "no error while typing");
            press(&mut app, KeyCode::Enter);
            let st = app.status.clone().unwrap();
            assert!(st.contains(">10Q"), "{st}");
            // a valid one leaves no message
            ctrl_f(&mut app);
            press(&mut app, KeyCode::Backspace);
            press(&mut app, KeyCode::Char('M'));
            press(&mut app, KeyCode::Enter);
            assert!(app.status.is_none(), "{:?}", app.status);
        }

        #[test]
        fn the_quick_filter_uses_the_apps_clock_for_time_rules() {
            let (_t, mut app) = rules_app();
            // every file is minutes old; as of 3 days from now they are
            // older than 2 days
            app.clock = || std::time::SystemTime::now() + Duration::from_secs(3 * 86_400);
            ctrl_f(&mut app);
            type_text(&mut app, "older:2d");
            assert!(shown(&app).contains(&"new.tmp".to_string()));
            press(&mut app, KeyCode::Enter);
            app.panels[0].reload();
            assert!(
                shown(&app).contains(&"new.tmp".to_string()),
                "a reload keeps the moment the filter was typed"
            );
        }

        #[test]
        fn the_cursor_extension_of_a_dot_name_means_files_without_one() {
            let (t, mut app) = rules_app();
            fs::write(t.path().join(".gitignore"), "x").unwrap();
            fs::write(t.path().join("x.tar.gz"), "x").unwrap();
            fs::write(t.path().join("y.gz"), "x").unwrap();
            press(&mut app, KeyCode::Char('.')); // show hidden
            app.panels[0].reload();
            cursor_to(&mut app, ".gitignore");
            press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
            assert_eq!(selected(&app), [".gitignore", ".h"]);
            cursor_to(&mut app, "x.tar.gz");
            press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
            assert_eq!(
                selected(&app),
                [".gitignore", ".h", "x.tar.gz", "y.gz"],
                "the extension is the last one"
            );
        }

        #[test]
        fn alt_equals_and_alt_minus_select_and_unselect_the_cursor_extension() {
            let (_t, mut app) = rules_app();
            cursor_to(&mut app, "a.rs");
            press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
            assert_eq!(selected(&app), ["B.RS", "a.rs", "한글 파일.rs"]);
            let text = draw_text(&mut app, 100, 24);
            assert!(
                text.contains("3개 선택") || text.contains("3 selected"),
                "{text}"
            );
            cursor_to(&mut app, "B.RS");
            press_mods(&mut app, KeyCode::Char('-'), KeyModifiers::ALT);
            assert!(selected(&app).is_empty());
            // a folder is ignored, with a hint
            cursor_to(&mut app, "adir");
            press_mods(&mut app, KeyCode::Char('='), KeyModifiers::ALT);
            assert!(selected(&app).is_empty());
            assert!(app.status.is_some());
        }

        #[test]
        fn the_quick_filter_takes_conditions_and_ignores_a_half_typed_one() {
            let (_t, mut app) = rules_app();
            ctrl_f(&mut app);
            type_text(&mut app, ">");
            assert!(app.filter_input.is_some());
            assert!(
                shown(&app).contains(&"small.log".to_string()),
                "no filter yet"
            );
            assert!(app.panels[0].filter_invalid());
            type_text(&mut app, "10M");
            assert_eq!(shown(&app), ["..", "big.log"]);
            assert!(!app.panels[0].filter_invalid());
            press(&mut app, KeyCode::Enter);
            assert_eq!(shown(&app), ["..", "big.log"]);
            let text = draw_text(&mut app, 100, 24);
            assert!(text.contains(">10M"), "{text}");
        }

        #[test]
        fn the_help_lists_the_extension_keys_and_the_rule_syntax() {
            let (_t, app) = rules_app();
            let help = crate::screen::help_lines(&app.settings.keymap).join("\n");
            assert!(help.contains("Alt+=") && help.contains("Alt+-"), "{help}");
            for needle in [">10M", "newer:7d", "ext:rs,toml", "kind:dir", "\\>"] {
                assert!(help.contains(needle), "{needle}");
            }
        }

        #[test]
        fn pattern_select_only_reaches_what_the_filter_shows() {
            let (_t, mut app) = files_app();
            ctrl_f(&mut app);
            type_text(&mut app, "md");
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Char('+'));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.panels[0].selected.len(), 1);
            press(&mut app, KeyCode::Esc); // nothing open: harmless
            assert_eq!(app.panels[0].filter(), Some("md"));
        }
    }

    #[test]
    fn alt_f10_opens_the_tree_on_the_current_folder_and_enter_goes_there() {
        let (t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        cursor_to(&mut app, "adir");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        let adir = root.join("adir");
        assert_eq!(app.panels[0].cwd, adir);
        tree_inside(&mut app, t.path());
        alt_f10(&mut app);
        settle_tree(&mut app);
        let tree = app.tree.as_ref().expect("tree open");
        assert_eq!(tree.cursor(), adir.as_path());
        // the siblings of adir are listed, files are not
        let names: Vec<String> = tree.rows().iter().map(|r| r.name.clone()).collect();
        assert!(names.contains(&"bdir".to_string()) && !names.contains(&"f.txt".to_string()));
        let text = draw_text(&mut app, 80, 24);
        assert!(
            text.contains("디렉터리 트리") || text.contains("디 렉 터 리"),
            "{text}"
        );
        // Left closes adir, Left again goes up to root; Down to bdir; Enter
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.tree.as_ref().unwrap().cursor(), root.as_path());
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(
            app.tree.as_ref().unwrap().cursor(),
            root.join("bdir").as_path()
        );
        press(&mut app, KeyCode::Enter);
        assert!(app.tree.is_none());
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("bdir"));
        drop(t);
    }

    #[test]
    fn the_tree_lists_favorites_and_recent_folders_to_go_to() {
        let (t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let bdir = root.join("bdir");
        app.favorites = hot(vec![bdir.clone()]);
        // visit adir and come back: it is recent
        cursor_to(&mut app, "adir");
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        press(&mut app, KeyCode::Backspace);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root);
        tree_inside(&mut app, t.path());
        alt_f10(&mut app);
        settle_tree(&mut app);
        let tree = app.tree.as_ref().unwrap();
        assert_eq!(tree.cursor(), root.as_path(), "still on the panel's folder");
        let text = draw_text(&mut app, 80, 24);
        assert!(
            text.contains("즐겨찾기 (F11)") || text.contains("Favorites (F11)"),
            "{text}"
        );
        assert!(
            text.contains("최근 방문 (F12)") || text.contains("Recent (F12)"),
            "{text}"
        );
        let places: Vec<PathBuf> = app
            .tree
            .as_ref()
            .unwrap()
            .rows()
            .iter()
            .filter(|r| r.kind == crate::tree::RowKind::Place)
            .map(|r| r.path.clone())
            .collect();
        assert_eq!(places.first(), Some(&bdir), "{places:?}");
        assert!(places.contains(&root.join("adir")), "{places:?}");
        assert!(
            !places.contains(&root),
            "not the folder it opened on: {places:?}"
        );
        // Home, then up past the recent folders to the favorite; Enter
        press(&mut app, KeyCode::Home);
        for _ in 0..places.len() {
            press(&mut app, KeyCode::Up);
        }
        assert_eq!(app.tree.as_ref().unwrap().cursor(), bdir.as_path());
        press(&mut app, KeyCode::Enter);
        assert!(app.tree.is_none());
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, bdir);
        drop(t);
    }

    #[test]
    fn esc_closes_the_tree_and_the_panel_stays() {
        let (_t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let here = app.panels[0].cwd.clone();
        tree_inside(&mut app, &here);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Esc);
        assert!(app.tree.is_none());
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root);
    }

    #[test]
    fn a_folder_gone_since_it_was_listed_keeps_the_panel_and_says_so() {
        let (t, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        let here = app.panels[0].cwd.clone();
        tree_inside(&mut app, &here);
        alt_f10(&mut app);
        settle_tree(&mut app);
        press(&mut app, KeyCode::Right); // root is open; open it again is a no-op
        press(&mut app, KeyCode::Down);
        assert_eq!(
            app.tree.as_ref().unwrap().cursor(),
            root.join("adir").as_path()
        );
        fs::remove_file(t.path().join("adir/inner.txt")).unwrap();
        fs::remove_dir(t.path().join("adir")).unwrap();
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root);
        assert!(app.panels[0].error.is_some(), "the panel says why");
    }

    #[test]
    fn the_tree_is_in_the_menu_and_help() {
        let (_t, mut app) = fixture();
        app.open_main_menu();
        assert!(menu_items(&app).iter().any(|i| i.contains("디렉터리 트리")));
        app.menu = None;
        app.open_help();
        let help = page_text(&app);
        assert!(
            help.contains("Alt+F10") && help.contains("디렉터리 트리"),
            "{help}"
        );
        assert!(help.contains("펼치기"), "{help}");
    }

    #[test]
    fn tick_is_false_when_idle() {
        let (_t, mut app) = fixture_job();
        assert!(!app.tick());
        assert!(!app.tick());
    }

    // ---- async directory loading ----

    use std::time::{Duration, Instant};

    /// Tick until no panel is loading (5s timeout).
    fn settle(app: &mut App) {
        let start = Instant::now();
        while app.panels.iter().any(|p| p.loading.is_some()) {
            assert!(start.elapsed() < Duration::from_secs(5), "load timed out");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Tick until the background task (if any) has been applied (5s timeout).
    fn settle_task(app: &mut App) {
        let start = Instant::now();
        while app.task.is_some() {
            assert!(start.elapsed() < Duration::from_secs(5), "task timed out");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Replace the loader with one that blocks until the returned mutex guard
    /// is dropped by the test.
    fn gate_loader(app: &mut App) -> Arc<Mutex<()>> {
        let gate = Arc::new(Mutex::new(()));
        let g = Arc::clone(&gate);
        app.loader = crate::loader::Loader::with_reader(Arc::new(move |dir, hidden| {
            drop(g.lock().unwrap());
            crate::panel::read_listing(dir, hidden)
        }));
        gate
    }

    #[test]
    fn disk_space_arrives_after_the_listing_and_only_for_its_folder() {
        let (_t, mut app) = fixture();
        let gate = Arc::new(Mutex::new(()));
        let g = Arc::clone(&gate);
        app.loader = crate::loader::Loader::with_readers(
            Arc::new(crate::panel::read_listing),
            Arc::new(move |_| {
                drop(g.lock().unwrap());
                Some((5, 10))
            }),
        );
        let held = gate.lock().unwrap();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        assert_eq!(
            app.panels[0].cwd,
            root.join("adir"),
            "listed without the space"
        );
        assert_eq!(app.panels[0].space, None);
        drop(held);
        let start = Instant::now();
        while app.panels[0].space.is_none() {
            assert!(start.elapsed() < Duration::from_secs(5));
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(app.panels[0].space, Some((5, 10)));
    }

    #[test]
    fn a_space_answer_for_an_earlier_visit_of_the_same_folder_is_dropped() {
        let (_t, mut app) = fixture();
        // each query waits for its own token
        let (go, tokens) = std::sync::mpsc::channel::<()>();
        let tokens = Mutex::new(tokens);
        let (entered_tx, entered) = std::sync::mpsc::channel::<()>();
        let entered_tx = Mutex::new(entered_tx);
        let calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let c = Arc::clone(&calls);
        app.loader = crate::loader::Loader::with_readers(
            Arc::new(crate::panel::read_listing),
            Arc::new(move |_| {
                let _ = entered_tx.lock().unwrap().send(());
                let _ = tokens.lock().unwrap().recv();
                let n = c.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                Some((n, n))
            }),
        );
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        // the worker holds the first query before the panel moves on
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        press(&mut app, KeyCode::Backspace);
        settle(&mut app);
        press(&mut app, KeyCode::Enter); // adir again
        settle(&mut app);
        let wait_calls = |n: u64| {
            let start = Instant::now();
            while calls.load(std::sync::atomic::Ordering::SeqCst) < n {
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(2));
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        // the answer for the first visit of adir
        go.send(()).unwrap();
        wait_calls(1);
        app.tick();
        assert_eq!(app.panels[0].space, None, "it belonged to the first visit");
        // the answer for this visit
        go.send(()).unwrap();
        wait_calls(2);
        app.tick();
        assert_eq!(app.panels[0].space, Some((2, 2)));
    }

    #[test]
    fn enter_dir_is_async_cwd_changes_after_tick() {
        let (tmp, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.panels[0].cwd, root);
        assert!(app.panels[0].loading.is_some());
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("adir"));
        assert_eq!(name_at(&app, 0), "..");
        assert!(app.panels[0].loading.is_none());
        let _ = tmp;
    }

    #[test]
    fn backspace_restores_focus_through_async_path() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down); // bdir
        press(&mut app, KeyCode::Enter);
        settle(&mut app);
        press(&mut app, KeyCode::Backspace);
        assert!(app.panels[0].loading.is_some());
        settle(&mut app);
        assert_eq!(name_at(&app, 0), "bdir");
    }

    #[test]
    fn other_panel_and_old_listing_usable_while_loading() {
        let (_t, mut app) = fixture();
        let gate = gate_loader(&mut app);
        let guard = gate.lock().unwrap();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert!(app.panels[0].loading.is_some());
        assert_eq!(app.status, None);
        // Old listing still navigable.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panels[0].cursor, 2);
        // Other panel fully usable.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert_eq!(app.panels[1].cursor, 2);
        assert!(app.panels[1].loading.is_none());
        assert!(!app.tick());
        assert_eq!(app.panels[0].cwd, root);
        drop(guard);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("adir"));
        assert_eq!(app.panels[1].cwd, root);
    }

    #[test]
    fn second_enter_supersedes_first() {
        let (_t, mut app) = fixture();
        let gate = gate_loader(&mut app);
        let guard = gate.lock().unwrap();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Enter);
        let first = app.panels[0].loading.as_ref().unwrap().id;
        press(&mut app, KeyCode::Down); // bdir
        press(&mut app, KeyCode::Enter);
        let second = app.panels[0].loading.as_ref().unwrap().id;
        assert_ne!(first, second);
        drop(guard);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root.join("bdir"));
    }

    #[test]
    fn toggle_hidden_is_async() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::Char('.'));
        assert!(app.panels[0].loading.is_some());
        settle(&mut app);
        assert!(app.panels[0].entries.iter().any(|e| e.name == ".h"));
    }

    #[test]
    fn load_failure_shows_error_status_and_keeps_cwd() {
        let (tmp, mut app) = fixture();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Down);
        let gate = gate_loader(&mut app);
        let guard = gate.lock().unwrap();
        press(&mut app, KeyCode::Enter);
        fs::remove_dir_all(tmp.path().join("adir")).unwrap();
        drop(guard);
        settle(&mut app);
        assert_eq!(app.panels[0].cwd, root);
        assert!(app.status.as_deref().is_some_and(|s| !s.is_empty()));
    }

    // ---- review fixes (phase A) ----

    #[test]
    fn conflict_dialog_defaults_to_skip() {
        let (tmp, mut app) = fixture_job();
        start_conflict(&mut app, &tmp);
        match &app.dialog.as_ref().unwrap().0 {
            Dialog::Choice { selected, .. } => assert_eq!(*selected, 1),
            d => panic!("{d:?}"),
        }
        press(&mut app, KeyCode::Enter); // bare Enter must be Skip
        wait_job(&mut app);
        assert_eq!(
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
            "OLD"
        );
    }

    #[test]
    fn conflict_event_does_not_replace_open_dialog() {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        app.panels[1].reload();
        select_down(&mut app);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::F(7)); // mkdir dialog while job runs
        let start = Instant::now();
        while app.pending_conflict.is_none() {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "conflict event never arrived"
            );
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(matches!(
            app.dialog.as_ref().unwrap().0,
            Dialog::Input { .. }
        ));
        press(&mut app, KeyCode::Esc);
        // no key was pressed for the job since it was confirmed: the question
        // does not jump out over the panel, it waits for Alt+J
        assert!(app.dialog.is_none());
        press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
        press(&mut app, KeyCode::Enter);
        match &app.dialog.as_ref().expect("conflict dialog queued").0 {
            Dialog::Choice { selected, .. } => assert_eq!(*selected, 1),
            d => panic!("{d:?}"),
        }
        press(&mut app, KeyCode::Esc);
        wait_job(&mut app);
    }

    #[cfg(unix)]
    #[test]
    fn dest_with_surrounding_spaces_is_not_trimmed() {
        let (tmp, mut app) = fixture_job();
        let odd = tmp.path().join(" sp ");
        fs::create_dir(&odd).unwrap();
        select_down(&mut app);
        press(&mut app, KeyCode::F(5));
        for _ in 0..500 {
            press(&mut app, KeyCode::Backspace);
        }
        type_str(&mut app, &odd.to_string_lossy());
        press(&mut app, KeyCode::Enter);
        assert!(app.job.is_some(), "status: {:?}", app.status);
        wait_job(&mut app);
        assert!(odd.join("a.txt").exists());
    }

    #[test]
    fn cancelled_move_keeps_partial_moves_undoable() {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/b.txt"), "OLD").unwrap();
        app.panels[1].reload();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::F(6));
        press(&mut app, KeyCode::Enter);
        wait_dialog(&mut app); // a.txt moved, b.txt conflicts
        press(&mut app, KeyCode::Esc);
        wait_job(&mut app);
        assert!(tmp.path().join("dst/a.txt").exists());
        assert_eq!(app.undo.len(), 1);
        assert_eq!(app.status.as_deref(), Some("취소됨 (처리 1개)"));
        ctrl_z(&mut app);
        wait_idle(&mut app);
        assert!(tmp.path().join("src/a.txt").exists());
    }

    #[test]
    fn job_summary_reports_partial_moves() {
        let mut r = OpReport::failed("");
        r.outcome = OpOutcome::Done;
        r.partial = 1;
        let s = job_summary(JobKind::Move, &r);
        assert!(s.contains("일부만 이동 1개"), "{s}");
        r.partial = 0;
        assert!(!job_summary(JobKind::Move, &r).contains("일부만"));
    }

    // ---- round 3 part B: worker trash / undo, source panel, warnings ----

    /// Blocks until `released` is set (2s safety timeout so a regression fails
    /// instead of hanging).
    fn block_until(released: &std::sync::atomic::AtomicBool) {
        let start = Instant::now();
        while !released.load(std::sync::atomic::Ordering::SeqCst) {
            if start.elapsed() > Duration::from_secs(2) {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn f8_trash_runs_on_worker_and_ui_stays_responsive() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        for n in ["f.txt", "g.txt"] {
            fs::write(tmp.path().join(n), "x").unwrap();
        }
        let released = Arc::new(AtomicBool::new(false));
        let store = Arc::new(FakeTrash::new());
        *store.gate.lock().unwrap() = Some(Arc::clone(&released));
        let mut app = App::with_trash(
            tmp.path().to_path_buf(),
            tmp.path().to_path_buf(),
            store.clone(),
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // f.txt selected, cursor g.txt
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none());
        assert_eq!(app.status.as_deref(), Some("휴지통으로 이동 중…"));
        // UI keys still work while the worker is blocked.
        press(&mut app, KeyCode::Up);
        assert_eq!(app.panels[0].cursor, 1);
        assert_eq!(app.status.as_deref(), Some("휴지통으로 이동 중…"));
        // a copy prompt opens (it would wait in the line), Esc drops it
        press(&mut app, KeyCode::F(5));
        assert!(app.dialog.is_some());
        press(&mut app, KeyCode::Esc);
        // a second delete (of g.txt only) is confirmed and waits behind the first
        // (f.txt left the selection when its delete was confirmed)
        assert!(app.panels[0].selected.is_empty());
        press(&mut app, KeyCode::Down); // cursor g.txt
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        assert!(
            app.status
                .as_deref()
                .unwrap()
                .starts_with("대기열에 넣음: 삭제"),
            "{:?}",
            app.status
        );
        assert_eq!(app.queue.waiting(), 1);
        assert!(store.trashed.lock().unwrap().is_empty());
        released.store(true, Ordering::SeqCst);
        wait_idle(&mut app);
        assert_eq!(app.status.as_deref(), Some("휴지통: 1개"));
        assert_eq!(store.trashed.lock().unwrap().len(), 2);
        assert!(app.panels[0].selected.is_empty());
        assert_eq!(app.undo.len(), 2, "one undo entry per finished job");
    }

    #[test]
    fn task_finish_does_not_clobber_in_flight_navigation() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("adir")).unwrap();
        fs::write(tmp.path().join("f.txt"), "x").unwrap();
        let released = Arc::new(AtomicBool::new(false));
        let trash = Arc::new(FakeTrash::new());
        *trash.gate.lock().unwrap() = Some(Arc::clone(&released));
        let root = tmp.path().to_path_buf();
        let mut app = App::with_trash(root.clone(), root.clone(), trash);
        // Entries: .., adir, f.txt. Trash f.txt in the background.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        assert!(app.task.is_some());
        // Meanwhile start a slow Enter on adir.
        let gate = gate_loader(&mut app);
        let guard = gate.lock().unwrap();
        press(&mut app, KeyCode::Up); // adir
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.panels[0].loading.as_ref().map(|r| r.kind),
            Some(LoadKind::Enter)
        );
        released.store(true, Ordering::SeqCst);
        let start = Instant::now();
        while app.task.is_some() {
            assert!(start.elapsed() < Duration::from_secs(5), "task stuck");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            app.panels[0].loading.as_ref().map(|r| r.kind),
            Some(LoadKind::Enter),
            "task finish replaced the pending navigation"
        );
        drop(guard);
        settle(&mut app);
        assert_eq!(
            app.panels[0].cwd.canonicalize().unwrap(),
            root.join("adir").canonicalize().unwrap()
        );
    }

    #[test]
    fn task_finish_during_navigation_reloads_after_the_load() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("adir")).unwrap();
        fs::write(tmp.path().join("f.txt"), "x").unwrap();
        let released = Arc::new(AtomicBool::new(false));
        let trash = Arc::new(FakeTrash::new());
        *trash.gate.lock().unwrap() = Some(Arc::clone(&released));
        let root = tmp.path().to_path_buf();
        let mut app = App::with_trash(root.clone(), root.clone(), trash);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        assert!(app.task.is_some());
        // Loader that lists first, then blocks: the listing predates the task's end.
        let listed = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(Mutex::new(()));
        let (l, g) = (Arc::clone(&listed), Arc::clone(&gate));
        app.loader = crate::loader::Loader::with_reader(Arc::new(move |dir, hidden| {
            let res = crate::panel::read_listing(dir, hidden);
            l.store(true, Ordering::SeqCst);
            drop(g.lock().unwrap());
            res
        }));
        let guard = gate.lock().unwrap();
        press(&mut app, KeyCode::Up); // adir
        press(&mut app, KeyCode::Enter);
        let start = Instant::now();
        while !listed.load(Ordering::SeqCst) {
            assert!(start.elapsed() < Duration::from_secs(5), "reader stuck");
            std::thread::sleep(Duration::from_millis(2));
        }
        released.store(true, Ordering::SeqCst);
        while app.task.is_some() {
            assert!(start.elapsed() < Duration::from_secs(5), "task stuck");
            app.tick();
            std::thread::sleep(Duration::from_millis(2));
        }
        // The task's side effect lands after the navigation listing was read.
        fs::write(root.join("adir/new.txt"), "n").unwrap();
        drop(guard);
        settle(&mut app);
        assert_eq!(
            app.panels[0].cwd.canonicalize().unwrap(),
            root.join("adir").canonicalize().unwrap()
        );
        assert!(
            app.panels[0].entries.iter().any(|e| e.os_name == "new.txt"),
            "post-task change missing after navigation"
        );
    }

    #[test]
    fn f8_total_failure_is_reported_without_undo_entry() {
        let failing = Arc::new(FakeTrash::new());
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("f.txt"), "x").unwrap();
        let mut app = App::with_trash(
            tmp.path().to_path_buf(),
            tmp.path().to_path_buf(),
            failing.clone(),
        );
        let key = app.panels[0].cwd.join("f.txt");
        failing
            .fail_paths
            .lock()
            .unwrap()
            .insert(key, "boom".into());
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert_eq!(app.status.as_deref(), Some("오류: boom"));
        assert_eq!(app.undo.len(), 0);
    }

    #[test]
    fn f8_partial_failure_reports_counts_and_keeps_successes_undoable() {
        let (tmp, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        let _ = &tmp;
        fake.fail_paths
            .lock()
            .unwrap()
            .insert(root.join("g.txt"), "denied".into());
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Down); // f.txt
        press(&mut app, KeyCode::Char(' ')); // select f.txt, cursor g.txt
        press(&mut app, KeyCode::Char(' ')); // select g.txt
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert_eq!(app.status.as_deref(), Some("휴지통: 1개, 실패 1개: denied"));
        assert!(!root.join("f.txt").exists() && root.join("g.txt").exists());
        assert_eq!(app.undo.len(), 1);
        assert!(
            !app.panels[0].selected.contains(OsStr::new("f.txt")),
            "trashed one deselected"
        );
        assert!(app.panels[0].selected.contains(OsStr::new("g.txt")));
    }

    fn gated_undo_runner(released: Arc<std::sync::atomic::AtomicBool>) -> UndoRunner {
        Arc::new(move |op| {
            block_until(&released);
            UndoStack::apply(op)
        })
    }

    #[test]
    fn ctrl_z_runs_on_worker_second_ctrl_z_reports_busy() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (tmp, mut app, _f) = fixture_trash();
        let dir = tmp.path().join("made");
        fs::create_dir(&dir).unwrap();
        app.undo.push(UndoOp::Mkdir { path: dir.clone() });
        let released = Arc::new(AtomicBool::new(false));
        app.undo_runner = gated_undo_runner(Arc::clone(&released));
        ctrl_z(&mut app);
        assert_eq!(app.status.as_deref(), Some("되돌리는 중…"));
        assert!(dir.exists(), "not reversed yet");
        assert_eq!(app.undo.len(), 0);
        press(&mut app, KeyCode::Down); // UI still responsive
        assert_eq!(app.panels[0].cursor, 1);
        ctrl_z(&mut app);
        assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
        released.store(true, Ordering::SeqCst);
        wait_idle(&mut app);
        settle(&mut app);
        assert_eq!(app.status.as_deref(), Some("되돌림: 폴더 생성 취소 made"));
        assert!(!dir.exists());
    }

    #[test]
    fn failed_undo_pushes_retry_back_after_completion() {
        let (tmp, mut app, _f) = fixture_trash();
        let (o, n) = (tmp.path().join("o"), tmp.path().join("n"));
        fs::write(&n, "2").unwrap();
        fs::write(&o, "blocker").unwrap();
        app.undo.push(UndoOp::Move {
            pairs: vec![(o, n)],
            removed_dirs: vec![],
        });
        ctrl_z(&mut app);
        assert_eq!(app.undo.len(), 0);
        wait_idle(&mut app);
        assert_eq!(app.undo.len(), 1, "failed part kept for retry");
        assert!(app.status.as_deref().unwrap().contains("일부 실패"));
    }

    #[test]
    fn finished_job_clears_selection_of_its_source_panel_only() {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        app.panels[1].reload();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' ')); // left: a.txt selected
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Down); // a.txt
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        wait_dialog(&mut app); // blocked on conflict
        app.dialog = None;
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Down); // right: a.txt
        press(&mut app, KeyCode::Char(' '));
        assert!(app.panels[1].selected.contains(OsStr::new("a.txt")));
        app.job
            .as_ref()
            .unwrap()
            .handle
            .answer(ConflictAnswer::OverwriteAll);
        wait_job(&mut app);
        assert!(app.panels[0].selected.is_empty(), "source panel cleared");
        assert!(
            app.panels[1].selected.contains(OsStr::new("a.txt")),
            "other panel's selection kept"
        );
    }

    #[test]
    fn job_summary_reports_warnings() {
        let mut r = OpReport::failed("");
        r.outcome = OpOutcome::Done;
        assert!(!job_summary(JobKind::Move, &r).contains("경고"));
        r.warnings = vec!["x: 빈 원본 폴더 삭제 실패".into(), "y".into()];
        let s = job_summary(JobKind::Move, &r);
        assert!(s.contains("경고 2개"), "{s}");
        assert!(s.contains("x: 빈 원본 폴더 삭제 실패"), "{s}");
    }

    // ---- OS trash: Alt+F8 view (Linux), Finder (macOS), undo ----

    use std::sync::atomic::Ordering;

    fn alt_f8(app: &mut App) {
        app.handle_key(KeyEvent::new_with_kind(
            KeyCode::F(8),
            KeyModifiers::ALT,
            KeyEventKind::Press,
        ));
    }

    /// Alt+F8 and wait for the listing.
    fn enter_trash(app: &mut App) {
        alt_f8(app);
        wait_idle(app);
    }

    fn trash_files(fake: &Fake, paths: &[PathBuf]) {
        for (_, r) in fake.delete(paths) {
            r.unwrap();
        }
    }

    fn view_names(app: &App, idx: usize) -> Vec<String> {
        app.trash_views[idx]
            .as_ref()
            .map(|v| v.entries.iter().map(|e| e.name()).collect())
            .unwrap_or_default()
    }

    fn dialog_title(app: &App) -> String {
        match &app.dialog {
            Some((
                Dialog::Input { title, .. }
                | Dialog::Confirm { title, .. }
                | Dialog::Choice { title, .. },
                _,
            )) => title.clone(),
            None => String::new(),
        }
    }

    fn screen_text(app: &mut App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        // Skip the filler cell that follows each wide character.
        let mut out = String::new();
        let mut skip = false;
        for c in terminal.backend().buffer().content() {
            if std::mem::take(&mut skip) {
                continue;
            }
            out.push_str(c.symbol());
            skip = unicode_width::UnicodeWidthStr::width(c.symbol()) > 1;
        }
        out
    }

    #[test]
    fn alt_f8_enters_trash_view_loading_on_worker() {
        let (tmp, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        trash_files(&fake, &[root.join("g.txt")]);
        alt_f8(&mut app);
        let view = app.trash_views[0].as_ref().expect("view opened at once");
        assert!(view.loading);
        assert!(app.trash_views[1].is_none());
        assert_eq!(app.status.as_deref(), Some("휴지통 읽는 중…"));
        wait_idle(&mut app);
        assert!(!app.trash_views[0].as_ref().unwrap().loading);
        assert_eq!(view_names(&app, 0), ["g.txt", "f.txt"], "newest first");
        assert_eq!(app.trash_views[0].as_ref().unwrap().prev_cwd, root);
        let text = screen_text(&mut app);
        assert!(text.contains("휴지통"));
        assert!(text.contains("g.txt") && text.contains("f.txt"));
        assert!(text.contains("복원") && text.contains("삭제"));
        let _ = tmp;
    }

    #[test]
    fn trash_view_keys_move_cursor_and_space_selects() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        for n in ["f.txt", "g.txt", "adir"] {
            trash_files(&fake, &[root.join(n)]);
        }
        enter_trash(&mut app);
        screen_text(&mut app); // sets the page height
        let cursor = |app: &App| app.trash_views[0].as_ref().unwrap().cursor;
        press(&mut app, KeyCode::Down);
        assert_eq!(cursor(&app), 1);
        press(&mut app, KeyCode::End);
        assert_eq!(cursor(&app), 2);
        press(&mut app, KeyCode::PageUp);
        assert_eq!(cursor(&app), 0);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(cursor(&app), 2);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Char(' '));
        assert_eq!(cursor(&app), 1);
        assert_eq!(app.trash_views[0].as_ref().unwrap().selected.len(), 1);
        press(&mut app, KeyCode::Up);
        assert_eq!(cursor(&app), 0);
        assert_eq!(app.panels[0].cursor, 0, "normal panel untouched");
    }

    #[test]
    fn enter_restores_current_entry_through_the_backend() {
        let (tmp, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        enter_trash(&mut app);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("복원 중…"));
        wait_idle(&mut app);
        assert_eq!(
            *fake.restore_calls.lock().unwrap(),
            vec![vec![root.join("f.txt")]]
        );
        assert_eq!(fs::read_to_string(root.join("f.txt")).unwrap(), "x");
        assert_eq!(app.status.as_deref(), Some("복원: 1개"));
        assert!(view_names(&app, 0).is_empty(), "list refreshed");
        assert!(app.trash_views[0].is_some(), "still in trash view");
        // the other (normal) panel showing that directory was reloaded
        settle(&mut app);
        assert!(app.panels[1].entries.iter().any(|e| e.name == "f.txt"));
        let _ = tmp;
    }

    #[test]
    fn f5_restores_all_selected_entries() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        for n in ["f.txt", "g.txt"] {
            trash_files(&fake, &[root.join(n)]);
        }
        enter_trash(&mut app);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::F(5));
        wait_idle(&mut app);
        assert!(root.join("f.txt").exists() && root.join("g.txt").exists());
        assert_eq!(app.status.as_deref(), Some("복원: 2개"));
        assert!(app.trash_views[0].as_ref().unwrap().selected.is_empty());
    }

    #[test]
    fn restore_skips_entries_changed_since_the_view_listed_them() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        enter_trash(&mut app);
        fake.bump_times();
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(!root.join("f.txt").exists());
        assert!(fake.restore_calls.lock().unwrap().is_empty());
        let st = app.status.clone().unwrap();
        assert!(st.contains("휴지통 항목이 바뀌어 건너뜀"), "{st}");
    }

    #[test]
    fn restore_collision_is_skipped_and_reported_without_overwriting() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        fs::write(root.join("f.txt"), "newer").unwrap();
        enter_trash(&mut app);
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(app.dialog.is_none(), "no rename/destination prompt");
        assert_eq!(fs::read_to_string(root.join("f.txt")).unwrap(), "newer");
        assert_eq!(
            app.status.as_deref(),
            Some(
                format!(
                    "원래 위치에 같은 이름이 있어 건너뜀: {}",
                    root.join("f.txt").display()
                )
                .as_str()
            )
        );
        assert_eq!(view_names(&app, 0), ["f.txt"], "item stays in the trash");
    }

    #[test]
    fn restore_of_unknown_original_location_is_refused() {
        let (_t, mut app, fake) = fixture_trash();
        fake.add_orphan("lost.txt");
        enter_trash(&mut app);
        press(&mut app, KeyCode::Enter);
        assert!(app.dialog.is_none(), "no destination prompt");
        wait_idle(&mut app);
        assert!(fake.restore_calls.lock().unwrap().is_empty());
        let s = app.status.clone().unwrap();
        assert!(s.contains("원래 위치를 알 수 없어"), "{s}");
        assert!(s.contains("lost.txt"), "{s}");
        assert_eq!(view_names(&app, 0), ["lost.txt"]);
    }

    #[test]
    fn restore_with_unknown_items_restores_the_known_ones() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        fake.add_orphan("lost.txt");
        enter_trash(&mut app);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(root.join("f.txt").exists());
        let s = app.status.clone().unwrap();
        assert!(
            s.contains("복원: 1개") && s.contains("원래 위치를 알 수 없어"),
            "{s}"
        );
    }

    #[test]
    fn f8_in_trash_view_purges_after_danger_confirm() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        for n in ["f.txt", "g.txt"] {
            trash_files(&fake, &[root.join(n)]);
        }
        enter_trash(&mut app);
        press(&mut app, KeyCode::F(8));
        assert_eq!(dialog_title(&app), "영구 삭제");
        let Some((
            Dialog::Confirm {
                message, danger, ..
            },
            _,
        )) = &app.dialog
        else {
            panic!("expected confirm dialog");
        };
        assert!(*danger);
        assert_eq!(message, &["g.txt"]);
        press(&mut app, KeyCode::Char('n'));
        assert!(app.dialog.is_none());
        assert_eq!(fake.count(), 2, "cancel keeps items");
        assert!(fake.purge_calls.lock().unwrap().is_empty());
        press(&mut app, KeyCode::Char(' ')); // select g.txt
        press(&mut app, KeyCode::Char(' ')); // select f.txt
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.status.as_deref(), Some("영구 삭제 중…"));
        wait_idle(&mut app);
        assert_eq!(fake.count(), 0);
        assert!(view_names(&app, 0).is_empty());
        assert_eq!(app.status.as_deref(), Some("영구 삭제: 2개"));
        assert!(!root.join("f.txt").exists());
    }

    #[test]
    fn purge_only_touches_the_selected_items() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        for n in ["f.txt", "g.txt"] {
            trash_files(&fake, &[root.join(n)]);
        }
        enter_trash(&mut app);
        press(&mut app, KeyCode::Char(' ')); // g.txt only
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert_eq!(fake.names(), ["f.txt"]);
        assert_eq!(fake.purge_calls.lock().unwrap().len(), 1);
        assert_eq!(fake.purge_calls.lock().unwrap()[0].len(), 1);
    }

    #[test]
    fn purge_matches_a_fresh_listing_and_skips_vanished_items() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        enter_trash(&mut app);
        let stale = app.trash_views[0].as_ref().unwrap().entries[0].clone();
        // Behind the view's back the item is purged and a new one with the
        // same name takes its place (different id).
        fake.purge(std::slice::from_ref(&stale)).unwrap();
        fake.purge_calls.lock().unwrap().clear();
        fs::write(root.join("f.txt"), "newer").unwrap();
        trash_files(&fake, &[root.join("f.txt")]);
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert_eq!(fake.count(), 1, "new item survives");
        assert!(
            fake.purge_calls.lock().unwrap().is_empty(),
            "nothing left to purge, so no backend call"
        );
        let s = app.status.clone().unwrap();
        assert!(s.contains("건너뜀 1개"), "{s}");
    }

    #[test]
    fn esc_and_backspace_return_to_previous_directory() {
        for key in [KeyCode::Esc, KeyCode::Backspace] {
            let (_t, mut app, _fake) = fixture_trash();
            let root = app.panels[0].cwd.clone();
            enter_trash(&mut app);
            press(&mut app, key);
            assert!(app.trash_views[0].is_none());
            assert_eq!(app.panels[0].cwd, root, "{key:?} did not navigate up");
            assert!(!screen_text(&mut app).contains("Restore"));
        }
    }

    #[test]
    fn other_function_keys_are_disabled_in_trash_view() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        enter_trash(&mut app);
        for n in [1, 2, 3, 4, 6, 7, 9] {
            app.status = None;
            press(&mut app, KeyCode::F(n));
            assert_eq!(
                app.status.as_deref(),
                Some("휴지통에서는 사용할 수 없음"),
                "F{n}"
            );
            assert!(app.dialog.is_none());
        }
        assert!(app.job.is_none() && app.task.is_none());
        alt_f8(&mut app); // already there: no reload, no change
        assert!(app.task.is_none());
    }

    #[test]
    fn left_and_right_go_to_the_panel_on_that_side() {
        let (_t, mut app) = fixture();
        for (code, want) in [
            (KeyCode::Left, 0), // already there: nothing happens
            (KeyCode::Right, 1),
            (KeyCode::Right, 1),
            (KeyCode::Left, 0),
        ] {
            press(&mut app, code);
            assert_eq!(app.active, want, "{code:?}");
        }
        // the cursor and the selection of neither panel move
        assert_eq!((app.panels[0].cursor, app.panels[1].cursor), (0, 0));
        // Tab still goes to the other one
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.active, 1);
    }

    #[test]
    fn left_and_right_leave_and_reach_the_trash_view() {
        let (_t, mut app, _f) = fixture_trash();
        enter_trash(&mut app);
        assert!(app.trash_views[0].is_some());
        press(&mut app, KeyCode::Left);
        assert_eq!(app.active, 0);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.active, 1);
        press(&mut app, KeyCode::Left);
        assert_eq!(app.active, 0);
        assert!(app.trash_views[0].is_some(), "the view stays open");
    }

    #[test]
    fn left_and_right_choose_a_button_in_a_dialog_and_leave_the_panel() {
        let (tmp, mut app) = fixture_job();
        fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
        app.panels[1].reload();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(5));
        press(&mut app, KeyCode::Enter);
        wait_dialog(&mut app);
        let chosen = |app: &App| match &app.dialog {
            Some((Dialog::Choice { selected, .. }, _)) => *selected,
            _ => panic!("not the conflict question"),
        };
        let first = chosen(&app);
        press(&mut app, KeyCode::Right);
        assert_ne!(chosen(&app), first);
        press(&mut app, KeyCode::Left);
        assert_eq!(chosen(&app), first);
        assert_eq!(app.active, 0);
        press(&mut app, KeyCode::Esc);
        wait_job(&mut app);
    }

    #[test]
    fn f10_quits_from_trash_view_and_tab_switches_panels() {
        let (_t, mut app, _fake) = fixture_trash();
        enter_trash(&mut app);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.active, 1);
        press(&mut app, KeyCode::Down); // normal panel navigation again
        assert_eq!(app.panels[1].cursor, 1);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::F(10));
        assert!(!app.running);
    }

    #[test]
    fn alt_f8_while_task_runs_reports_busy() {
        let (_t, mut app, fake) = fixture_trash();
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *fake.gate.lock().unwrap() = Some(Arc::clone(&released));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        alt_f8(&mut app);
        assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
        assert!(app.trash_views[0].is_none());
        released.store(true, Ordering::SeqCst);
        wait_idle(&mut app);
    }

    #[test]
    fn empty_trash_view_ignores_restore_and_purge() {
        let (_t, mut app, _fake) = fixture_trash();
        enter_trash(&mut app);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::F(8));
        assert!(app.dialog.is_none() && app.task.is_none());
    }

    #[test]
    fn trash_list_error_is_shown() {
        let (_t, mut app, fake) = fixture_trash();
        *fake.fail_list.lock().unwrap() = Some("휴지통 접근 불가".into());
        enter_trash(&mut app);
        assert_eq!(app.status.as_deref(), Some("오류: 휴지통 접근 불가"));
        let v = app.trash_views[0].as_ref().unwrap();
        assert!(!v.loading);
        assert_eq!(v.error.as_deref(), Some("휴지통 접근 불가"));
    }

    #[test]
    fn purge_in_one_panel_refreshes_the_other_trash_view() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        for n in ["f.txt", "g.txt"] {
            trash_files(&fake, &[root.join(n)]);
        }
        enter_trash(&mut app);
        press(&mut app, KeyCode::Tab);
        enter_trash(&mut app);
        press(&mut app, KeyCode::Tab);
        assert_eq!(view_names(&app, 1).len(), 2);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(view_names(&app, 0).is_empty());
        assert!(view_names(&app, 1).is_empty(), "other panel is stale");
    }

    #[test]
    fn restore_in_one_panel_refreshes_the_other_trash_view() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        trash_files(&fake, &[root.join("f.txt")]);
        enter_trash(&mut app);
        press(&mut app, KeyCode::Tab);
        enter_trash(&mut app);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(view_names(&app, 1).is_empty(), "other panel is stale");
    }

    // ---- macOS mode: no in-panel view, Finder does the work ----

    #[test]
    fn mac_alt_f8_opens_the_os_trash_on_a_worker() {
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fake = FakeTrash::mac();
        *fake.open_gate.lock().unwrap() = Some(Arc::clone(&released));
        let (_t, mut app, fake) = fixture_with(fake);
        alt_f8(&mut app);
        assert!(app.task.is_some(), "open runs as a background task");
        assert_eq!(app.status.as_deref(), Some("휴지통 여는 중…"));
        assert_eq!(fake.open_calls.load(Ordering::SeqCst), 0);
        press(&mut app, KeyCode::Down); // UI stays responsive
        released.store(true, Ordering::SeqCst);
        wait_idle(&mut app);
        assert_eq!(fake.open_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            app.status.as_deref(),
            Some("Finder 휴지통을 열었음 · 복원은 '되돌려 놓기'")
        );
    }

    #[test]
    fn mac_alt_f8_opens_the_os_trash_instead_of_a_view() {
        let (_t, mut app, fake) = fixture_with(FakeTrash::mac());
        alt_f8(&mut app);
        wait_idle(&mut app);
        assert_eq!(fake.open_calls.load(Ordering::SeqCst), 1);
        assert!(app.trash_views[0].is_none());
        assert!(app.task.is_none());
        assert_eq!(fake.list_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            app.status.as_deref(),
            Some("Finder 휴지통을 열었음 · 복원은 '되돌려 놓기'")
        );
    }

    #[test]
    fn f8_then_ctrl_z_on_mac_opens_the_trash_and_consumes_the_op() {
        let (_t, mut app, fake) = fixture_with(FakeTrash::mac());
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down); // f.txt
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert_eq!(app.undo.len(), 1);
        ctrl_z(&mut app);
        wait_idle(&mut app);
        assert_eq!(fake.open_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            app.status.as_deref(),
            Some("Finder 휴지통에서 '되돌려 놓기'로 복원하세요")
        );
        assert_eq!(app.undo.len(), 0, "op consumed");
        assert!(!root.join("f.txt").exists(), "hdir restores nothing itself");
        assert!(fake.restore_calls.lock().unwrap().is_empty());
    }

    // ---- Linux mode: Ctrl+Z after F8 ----

    #[test]
    fn f8_then_ctrl_z_restores_the_trashed_items_via_the_backend() {
        let (tmp, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        press(&mut app, KeyCode::Down); // adir
        press(&mut app, KeyCode::Char(' ')); // select adir, cursor f.txt
        press(&mut app, KeyCode::Char(' ')); // select f.txt
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Char('y'));
        wait_idle(&mut app);
        assert!(!root.join("f.txt").exists() && !root.join("adir").exists());
        assert_eq!(app.undo.len(), 1);
        assert_eq!(fake.count(), 2);
        ctrl_z(&mut app);
        wait_idle(&mut app);
        assert!(root.join("f.txt").exists() && root.join("adir").is_dir());
        assert_eq!(app.status.as_deref(), Some("되돌림: 휴지통 복원 2개"));
        assert_eq!(fake.count(), 0);
        assert_eq!(fake.open_calls.load(Ordering::SeqCst), 0);
        settle(&mut app);
        let _ = tmp;
    }

    #[test]
    fn f8_without_listing_warns_no_undo_info_and_pushes_no_undo_op() {
        let (_t, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        *fake.fail_list.lock().unwrap() = Some("busy".into());
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down); // f.txt
        press(&mut app, KeyCode::F(8));
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(!root.join("f.txt").exists(), "still trashed");
        let s = app.status.clone().unwrap();
        assert!(
            s.contains("휴지통: 1개") && s.contains("되돌리기 정보 없음"),
            "{s}"
        );
        assert_eq!(app.undo.len(), 0);
    }

    #[test]
    fn ctrl_z_after_trash_collision_reports_keeps_file_and_retry() {
        let (tmp, mut app, fake) = fixture_trash();
        let root = app.panels[0].cwd.clone();
        for _ in 0..3 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::F(8)); // g.txt
        press(&mut app, KeyCode::Char('y'));
        wait_idle(&mut app);
        fs::write(root.join("g.txt"), "new").unwrap();
        ctrl_z(&mut app);
        wait_idle(&mut app);
        let s = app.status.clone().unwrap();
        assert!(
            s.contains("원래 위치에 같은 이름이 있어 건너뜀")
                && s.contains(&root.join("g.txt").to_string_lossy().into_owned()),
            "{s}"
        );
        assert_eq!(fs::read_to_string(root.join("g.txt")).unwrap(), "new");
        assert_eq!(app.undo.len(), 1, "failed item kept for retry");
        assert_eq!(fake.count(), 1);
        let _ = tmp;
    }
    // ---- HDIR-13: F3 viewer ----

    fn cursor_to(app: &mut App, name: &str) {
        let i = app
            .active_panel()
            .entries
            .iter()
            .position(|e| e.name == name)
            .unwrap();
        app.active_panel_mut().cursor = i;
    }

    fn open_view(app: &mut App, name: &str) {
        cursor_to(app, name);
        press(app, KeyCode::F(3));
    }

    fn draw_app(app: &mut App, w: u16, h: u16) -> Vec<String> {
        use unicode_width::UnicodeWidthStr;
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer().clone();
        (0..h)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < w {
                    let sym = buf[(x, y)].symbol();
                    row.push_str(sym);
                    x += sym.width().max(1) as u16;
                }
                row
            })
            .collect()
    }

    #[test]
    fn f3_opens_viewer_and_loads_text_on_the_worker() {
        let (t, mut app) = fixture();
        fs::write(t.path().join("f.txt"), "하나\ntwo\n\tthree\n").unwrap();
        open_view(&mut app, "f.txt");
        let v = app.viewer.as_ref().unwrap();
        assert_eq!(v.path.file_name().unwrap(), "f.txt");
        assert_eq!(v.content, crate::viewer::Content::Loading);
        assert!(app.task.is_none(), "own slot, not the shared BgTask");
        assert!(app.viewer_load.is_some(), "load runs on a worker");
        settle_view(&mut app);
        match &app.viewer.as_ref().unwrap().content {
            crate::viewer::Content::Text { lines, truncated } => {
                assert_eq!(lines[..2], ["하나", "two"]);
                assert!(!truncated);
            }
            c => panic!("{c:?}"),
        }
        let rows = draw_app(&mut app, 60, 10);
        assert!(
            rows[0].contains("f.txt") && rows[0].contains("1/3"),
            "{rows:?}"
        );
        assert!(rows[1].starts_with("하나"));
    }

    #[test]
    fn f3_on_dir_or_parent_does_nothing() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(3)); // ".."
        assert!(app.viewer.is_none() && app.task.is_none() && app.status.is_none());
        open_view(&mut app, "adir");
        assert!(app.viewer.is_none() && app.task.is_none() && app.status.is_none());
    }

    #[test]
    fn viewer_swallows_panel_keys_and_closes_with_q_esc_f3_f10() {
        for close in [
            KeyCode::Char('q'),
            KeyCode::Esc,
            KeyCode::F(3),
            KeyCode::F(10),
        ] {
            let (_t, mut app) = fixture();
            open_view(&mut app, "f.txt");
            settle_view(&mut app);
            press(&mut app, KeyCode::Tab);
            assert_eq!(app.active, 0, "Tab goes to the viewer, not the panels");
            press(&mut app, close);
            assert!(app.viewer.is_none() && app.running, "{close:?}");
        }
    }

    #[test]
    fn viewer_scrolls_searches_and_hscrolls_through_the_keymap() {
        let (t, mut app) = fixture();
        let body: String = (0..50).map(|i| format!("line{i}\n")).collect();
        fs::write(t.path().join("f.txt"), body).unwrap();
        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        draw_app(&mut app, 40, 12); // 10 body rows
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.viewer.as_ref().unwrap().scroll, 10);
        press(&mut app, KeyCode::End);
        assert_eq!(app.viewer.as_ref().unwrap().scroll, 40);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Char('/'));
        for c in "line1".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let rows = draw_app(&mut app, 40, 12);
        assert!(rows[11].contains("/line1"), "{:?}", rows[11]);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.viewer.as_ref().unwrap().match_line, Some(1));
        press(&mut app, KeyCode::Char('n'));
        assert_eq!(app.viewer.as_ref().unwrap().match_line, Some(10));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Left);
        assert!(app.viewer.is_some());
    }

    #[test]
    fn typing_q_in_search_input_does_not_close_the_viewer() {
        let (_t, mut app) = fixture();
        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('q'));
        assert!(app.viewer.is_some());
        assert_eq!(app.viewer.as_ref().unwrap().input.as_deref(), Some("q"));
        press(&mut app, KeyCode::Esc);
        assert!(app.viewer.is_some(), "Esc only closes the input line");
        press(&mut app, KeyCode::Esc);
        assert!(app.viewer.is_none());
    }

    #[test]
    fn closing_the_viewer_while_loading_drops_the_result() {
        let (_t, mut app) = fixture();
        open_view(&mut app, "f.txt");
        press(&mut app, KeyCode::Char('q'));
        assert!(app.viewer.is_none());
        settle_view(&mut app);
        assert!(app.viewer.is_none());
    }

    #[test]
    fn binary_file_shows_kind_and_size_summary() {
        let (t, mut app) = fixture();
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&[0u8; 2000]);
        fs::write(t.path().join("f.txt"), &bytes).unwrap();
        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        let rows = draw_app(&mut app, 60, 8);
        assert!(
            rows.join("").contains("바이너리 파일 (PNG 이미지, 2.0K)"),
            "{rows:?}"
        );
    }

    #[test]
    fn viewer_uses_the_larger_cap_and_marks_truncation() {
        let (t, mut app) = fixture();
        let many: String = (0..120_000).map(|_| "x\n").collect();
        fs::write(t.path().join("f.txt"), many).unwrap();
        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        match &app.viewer.as_ref().unwrap().content {
            crate::viewer::Content::Text { lines, truncated } => {
                assert_eq!(lines.len(), 100_000);
                assert!(truncated);
            }
            c => panic!("{c:?}"),
        }
        let rows = draw_app(&mut app, 70, 6);
        assert!(
            rows[0].contains("잘림") && rows[0].contains("/100000"),
            "{:?}",
            rows[0]
        );
    }

    fn settle_view(app: &mut App) {
        let start = Instant::now();
        loop {
            app.tick();
            match &app.viewer {
                Some(v) if v.content == crate::viewer::Content::Loading => {}
                _ => return,
            }
            assert!(start.elapsed() < Duration::from_secs(5), "viewer timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn text_of(v: &crate::viewer::Viewer) -> String {
        match &v.content {
            crate::viewer::Content::Text { lines, .. } => lines.join("\n"),
            c => format!("{c:?}"),
        }
    }

    /// Loader that blocks on `f.txt` until the returned guard is dropped.
    fn gate_viewer_loader(app: &mut App) -> (Arc<Mutex<()>>, Arc<Mutex<Vec<String>>>) {
        let gate = Arc::new(Mutex::new(()));
        let g = Arc::clone(&gate);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let c = Arc::clone(&calls);
        app.viewer_loader = Arc::new(move |p: &std::path::Path| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            c.lock().unwrap().push(name.clone());
            if name == "f.txt" {
                drop(g.lock().unwrap());
            }
            Preview::Text {
                lines: vec![format!("loaded {name}")],
                truncated: false,
            }
        });
        (gate, calls)
    }

    #[test]
    fn closing_a_slow_viewer_load_frees_other_tasks_at_once() {
        let (t, mut app) = fixture();
        let (gate, _calls) = gate_viewer_loader(&mut app);
        let guard = gate.lock().unwrap();
        open_view(&mut app, "f.txt");
        press(&mut app, KeyCode::Esc);
        assert!(app.viewer.is_none());
        press(&mut app, KeyCode::F(7));
        assert!(app.dialog.is_some(), "mkdir dialog opens: {:?}", app.status);
        assert_ne!(app.status.as_deref(), Some("작업 진행 중"));
        type_str(&mut app, "newdir");
        press(&mut app, KeyCode::Enter);
        wait_idle(&mut app);
        assert!(t.path().join("newdir").is_dir());
        drop(guard);
        std::thread::sleep(Duration::from_millis(30));
        app.tick();
        assert!(app.viewer.is_none(), "late result is ignored");
    }

    #[test]
    fn a_late_result_of_an_abandoned_load_never_reaches_a_newer_viewer() {
        let (t, mut app) = fixture();
        fs::write(t.path().join("other.txt"), "x").unwrap();
        app.reload_panel(0, None);
        settle(&mut app);
        let (gate, _calls) = gate_viewer_loader(&mut app);
        let guard = gate.lock().unwrap();
        open_view(&mut app, "f.txt");
        press(&mut app, KeyCode::Esc);
        open_view(&mut app, "other.txt");
        settle_view(&mut app);
        assert_eq!(text_of(app.viewer.as_ref().unwrap()), "loaded other.txt");
        drop(guard);
        std::thread::sleep(Duration::from_millis(30));
        app.tick();
        assert_eq!(text_of(app.viewer.as_ref().unwrap()), "loaded other.txt");
    }

    #[test]
    fn viewer_opens_even_while_another_task_runs() {
        let (_t, mut app) = fixture();
        app.reload_config();
        open_view(&mut app, "f.txt");
        assert!(app.viewer.is_some());
        settle_view(&mut app);
        assert!(matches!(
            app.viewer.as_ref().unwrap().content,
            crate::viewer::Content::Text { .. }
        ));
    }

    #[test]
    fn f1_in_viewer_shows_viewer_help_over_it_and_esc_returns() {
        let (_t, mut app) = fixture();
        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        press(&mut app, KeyCode::F(1));
        let scr = app.screen.as_ref().expect("help opened");
        let all = scr.lines.join("\n");
        assert!(all.contains("[뷰어 / 도움말]"), "{all}");
        assert!(
            !all.contains("[패널]") && !all.contains("[휴지통]"),
            "{all}"
        );
        let rows = draw_app(&mut app, 80, 20);
        assert!(rows.join("").contains("뷰어 / 도움말"), "{rows:?}");
        press(&mut app, KeyCode::Esc);
        assert!(app.screen.is_none());
        assert!(app.viewer.is_some(), "back in the viewer");
    }

    #[cfg(unix)]
    #[test]
    fn f4_in_viewer_edits_the_viewed_file_then_reloads_the_view() {
        let (t, mut app) = fixture();
        let log = Log::default();
        let l = Arc::clone(&log);
        app.editor_runner = Arc::new(move |argv: &[OsString]| {
            let path = std::path::PathBuf::from(argv.last().unwrap());
            l.lock().unwrap().push(path.to_string_lossy().into_owned());
            fs::write(path, "edited body").unwrap();
            Ok(())
        });
        app.editor_vars = (None, Some("vim".into()));
        fs::write(t.path().join("f.txt"), "old body").unwrap();
        open_view(&mut app, "f.txt");
        settle_view(&mut app);
        assert_eq!(text_of(app.viewer.as_ref().unwrap()), "old body");
        press(&mut app, KeyCode::F(4));
        assert!(app.has_pending_edit());
        assert!(app.viewer.is_some());
        run_logged(&mut app, &log);
        assert!(log.lock().unwrap().iter().any(|e| e.ends_with("/f.txt")));
        let start = Instant::now();
        while text_of(app.viewer.as_ref().unwrap()) != "edited body" {
            app.tick();
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "view not reloaded"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    // ---- HDIR-14: F4 editor ----

    #[cfg(unix)]
    type Log = Arc<Mutex<Vec<String>>>;

    #[cfg(unix)]
    /// Fake editor that logs its argv and creates `new.txt` next to the file.
    fn fake_editor(app: &mut App, log: &Log, result: EditResult) {
        let log = Arc::clone(log);
        app.editor_runner = Arc::new(move |argv: &[OsString]| {
            let path = std::path::PathBuf::from(argv.last().unwrap());
            log.lock().unwrap().push(format!(
                "edit {}",
                argv.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("|")
            ));
            fs::write(path.with_file_name("new.txt"), "n").unwrap();
            result.clone()
        });
    }

    #[cfg(unix)]
    fn run_logged(app: &mut App, log: &Log) {
        let l = Arc::clone(log);
        app.run_edit(move |f| {
            l.lock().unwrap().push("suspend".into());
            let r = f();
            l.lock().unwrap().push("resume".into());
            Ok(r)
        });
    }

    #[cfg(unix)]
    #[test]
    fn f4_only_queues_the_edit_without_running_the_editor() {
        let (_t, mut app) = fixture();
        let log = Log::default();
        fake_editor(&mut app, &log, Ok(()));
        app.editor_vars = (None, Some("vim".into()));
        cursor_to(&mut app, "f.txt");
        press(&mut app, KeyCode::F(4));
        assert!(app.has_pending_edit());
        assert!(log.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn run_edit_suspends_runs_editor_inside_then_reloads_keeping_the_cursor() {
        let (t, mut app) = fixture();
        let log = Log::default();
        fake_editor(&mut app, &log, Ok(()));
        app.editor_vars = (Some("code -w".into()), Some("ignored".into()));
        cursor_to(&mut app, "f.txt");
        press(&mut app, KeyCode::F(4));
        run_logged(&mut app, &log);
        let got = log.lock().unwrap().clone();
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[0], "suspend");
        assert!(
            got[1].starts_with("edit code|-w|") && got[1].ends_with("/f.txt"),
            "{got:?}"
        );
        assert_eq!(got[2], "resume");
        assert!(!app.has_pending_edit());
        settle(&mut app);
        for (i, panel) in app.panels.iter().enumerate() {
            let names: Vec<_> = panel.entries.iter().map(|e| e.name.clone()).collect();
            assert!(
                names.contains(&"new.txt".to_string()),
                "panel {i} reloaded: {names:?}"
            );
        }
        assert_eq!(name_at(&app, 0), "f.txt", "cursor stays on the edited file");
        assert_eq!(app.status.as_deref(), Some("편집 완료: f.txt"));
        drop(t);
    }

    #[cfg(unix)]
    #[test]
    fn failed_editor_reports_error_and_still_reloads() {
        let (_t, mut app) = fixture();
        let log = Log::default();
        fake_editor(
            &mut app,
            &log,
            Err("편집기가 오류로 종료됨 (종료 코드 1)".into()),
        );
        cursor_to(&mut app, "f.txt");
        press(&mut app, KeyCode::F(4));
        run_logged(&mut app, &log);
        settle(&mut app);
        assert!(app.status.as_deref().unwrap().contains("종료 코드 1"));
        assert!(app.panels[0].entries.iter().any(|e| e.name == "new.txt"));
        assert_eq!(name_at(&app, 0), "f.txt");
    }

    #[cfg(unix)]
    #[test]
    fn terminal_suspend_failure_is_reported() {
        let (_t, mut app) = fixture();
        cursor_to(&mut app, "f.txt");
        press(&mut app, KeyCode::F(4));
        app.run_edit(|_| Err(std::io::Error::other("tty gone")));
        assert!(app.status.as_deref().unwrap().contains("tty gone"));
        assert!(!app.has_pending_edit());
    }

    #[test]
    fn f4_on_dir_or_parent_queues_nothing() {
        let (_t, mut app) = fixture();
        press(&mut app, KeyCode::F(4));
        cursor_to(&mut app, "adir");
        press(&mut app, KeyCode::F(4));
        assert!(!app.has_pending_edit() && app.status.is_none());
    }

    #[cfg(unix)]
    #[test]
    fn unparsable_editor_variable_is_a_status_error() {
        let (_t, mut app) = fixture();
        app.editor_vars = (Some("vim 'x".into()), None);
        cursor_to(&mut app, "f.txt");
        press(&mut app, KeyCode::F(4));
        assert!(!app.has_pending_edit());
        assert!(app.status.as_deref().unwrap().contains("VISUAL"));
    }

    #[cfg(windows)]
    #[test]
    fn f4_on_windows_queues_an_edit() {
        let (_t, mut app) = fixture();
        cursor_to(&mut app, "f.txt");
        press(&mut app, KeyCode::F(4));
        assert!(app.has_pending_edit(), "{:?}", app.status);
    }
    // ---- HDIR-16: modes ----

    #[test]
    fn ctrl_t_switches_layout_and_page_height() {
        let (_t, mut app) = fixture();
        let rows = draw_app(&mut app, 100, 30);
        assert_eq!(app.page_height, 24);
        assert!(!rows.iter().any(|r| r.starts_with("> ")));
        press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
        assert_eq!(app.mode, crate::config::Mode::Dev);
        let rows = draw_app(&mut app, 100, 30);
        assert_eq!(app.page_height, 16, "panels are shorter in Dev");
        assert!(rows[27].starts_with("> "), "{:?}", rows[27]);
        assert!(rows.iter().any(|r| r.contains("미리보기")));
        press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
        let rows = draw_app(&mut app, 100, 30);
        assert_eq!(app.page_height, 24);
        assert!(!rows.iter().any(|r| r.starts_with("> ")));
    }

    #[test]
    fn page_down_follows_the_dev_page_height() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..80 {
            fs::write(tmp.path().join(format!("f{i:02}.txt")), "x").unwrap();
        }
        let mut app = App::new(tmp.path().to_path_buf(), tmp.path().to_path_buf());
        settle(&mut app);
        press_mods(&mut app, KeyCode::Char('t'), KeyModifiers::CONTROL);
        draw_app(&mut app, 100, 30);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.panels[0].cursor, 16);
    }
    // ---- HDIR-15: preview panel ----

    fn dev_app() -> (TempDir, App) {
        let (t, mut app) = fixture();
        app.set_mode(Mode::Dev);
        app.preview_debounce = Duration::ZERO;
        (t, app)
    }

    fn settle_preview(app: &mut App) {
        let start = Instant::now();
        loop {
            app.tick();
            if !app.preview_pending() {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "preview timed out"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn counting_runner(app: &mut App) -> Log2 {
        let log = Log2::default();
        let l = Arc::clone(&log);
        app.preview_runner = Arc::new(move |p: &std::path::Path| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            l.lock().unwrap().push(name.clone());
            Preview::Text {
                lines: vec![format!("content of {name}")],
                truncated: false,
            }
        });
        log
    }

    type Log2 = Arc<Mutex<Vec<String>>>;

    #[test]
    fn dev_preview_shows_the_cursor_entry_text() {
        let (t, mut app) = dev_app();
        fs::write(t.path().join("f.txt"), "hello preview\n둘째 줄\n").unwrap();
        cursor_to(&mut app, "f.txt");
        app.tick();
        assert!(app.preview_pending(), "computed on a worker, not inline");
        let rows = draw_app(&mut app, 100, 30);
        assert!(rows.iter().any(|r| r.contains("읽는 중")), "{rows:?}");
        settle_preview(&mut app);
        let rows = draw_app(&mut app, 100, 30);
        let pv: Vec<_> = rows[19..27].iter().map(|r| r.replace(' ', "")).collect();
        assert!(pv[0].contains("미리보기:f.txt"), "{pv:?}");
        assert!(pv[1].contains("hellopreview"), "{pv:?}");
        assert!(pv[2].contains("둘째줄"), "{pv:?}");
    }

    #[test]
    fn classic_mode_computes_no_preview() {
        let (_t, mut app) = fixture();
        let log = counting_runner(&mut app);
        app.preview_debounce = Duration::ZERO;
        cursor_to(&mut app, "f.txt");
        for _ in 0..5 {
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(log.lock().unwrap().is_empty());
        assert!(!app.preview_pending());
    }

    #[test]
    fn debounce_computes_only_the_latest_cursor_position() {
        let (_t, mut app) = dev_app();
        let log = counting_runner(&mut app);
        app.preview_debounce = Duration::from_millis(60);
        cursor_to(&mut app, "adir");
        app.tick();
        cursor_to(&mut app, "bdir");
        app.tick();
        cursor_to(&mut app, "f.txt");
        app.tick();
        assert!(
            log.lock().unwrap().is_empty(),
            "nothing before the debounce"
        );
        std::thread::sleep(Duration::from_millis(90));
        settle_preview(&mut app);
        assert_eq!(*log.lock().unwrap(), ["f.txt"]);
    }

    #[test]
    fn stale_results_are_dropped_by_id() {
        let (_t, mut app) = dev_app();
        let gate = Arc::new(Mutex::new(()));
        let guard = gate.lock().unwrap();
        let g = Arc::clone(&gate);
        let log = Log2::default();
        let l = Arc::clone(&log);
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let done_tx = Mutex::new(done_tx);
        app.preview_runner = Arc::new(move |p: &std::path::Path| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            l.lock().unwrap().push(name.clone());
            if name == "f.txt" {
                drop(g.lock().unwrap());
            }
            let result = Preview::Text {
                lines: vec![format!("content of {name}")],
                truncated: false,
            };
            if name == "f.txt" {
                // The worker is about to send its (now stale) result.
                done_tx.lock().unwrap().send(()).unwrap();
            }
            result
        });
        cursor_to(&mut app, "f.txt");
        app.tick(); // slow request for f.txt is now blocked
        cursor_to(&mut app, "bdir");
        app.tick();
        drop(guard); // the stale f.txt result lands now
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("f.txt worker finished and sent its result");
        // bdir's worker can only start once the stale f.txt result has been
        // received (and dropped): wait for that.
        let start = Instant::now();
        while !log.lock().unwrap().contains(&"bdir".to_string()) {
            app.tick();
            assert!(start.elapsed() < Duration::from_secs(5), "bdir never ran");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            // bdir's own result may already be here
            !format!("{:?}", app.preview.shown).contains("content of f.txt"),
            "stale f.txt result must not be shown: {:?}",
            app.preview.shown
        );
        settle_preview(&mut app);
        assert!(
            matches!(app.preview_shown(), Some(Preview::Text { lines, .. }) if lines[0] == "content of bdir"),
            "{:?}",
            app.preview_shown()
        );
    }

    #[test]
    fn rapid_cursor_moves_keep_one_read_in_flight_and_the_latest_pending() {
        let (_t, mut app) = dev_app();
        let gate = Arc::new(Mutex::new(()));
        let guard = gate.lock().unwrap();
        let g = Arc::clone(&gate);
        let log = Log2::default();
        let l = Arc::clone(&log);
        app.preview_runner = Arc::new(move |p: &std::path::Path| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            l.lock().unwrap().push(name.clone());
            drop(g.lock().unwrap());
            Preview::Text {
                lines: vec![format!("content of {name}")],
                truncated: false,
            }
        });
        let names = ["adir", "bdir", "f.txt"];
        for i in 0..10 {
            cursor_to(&mut app, names[i % 3]); // last move: names[0] = adir
            app.tick();
        }
        std::thread::sleep(Duration::from_millis(60));
        app.tick();
        assert!(
            log.lock().unwrap().len() <= 1,
            "one read in flight: {:?}",
            log.lock().unwrap()
        );
        drop(guard);
        settle_preview(&mut app);
        assert!(
            log.lock().unwrap().len() <= 2,
            "in flight + latest pending only: {:?}",
            log.lock().unwrap()
        );
        assert_eq!(log.lock().unwrap().last().unwrap(), "adir");
        assert!(
            matches!(app.preview_shown(), Some(Preview::Text { lines, .. }) if lines[0] == "content of adir"),
            "{:?}",
            app.preview_shown()
        );
    }

    #[test]
    fn old_result_is_not_shown_for_a_different_entry() {
        let (_t, mut app) = dev_app();
        counting_runner(&mut app);
        cursor_to(&mut app, "f.txt");
        settle_preview(&mut app);
        assert!(app.preview_shown().is_some());
        cursor_to(&mut app, "adir");
        app.tick();
        assert!(app.preview_shown().is_none(), "no stale content for adir");
        let rows = draw_app(&mut app, 100, 30);
        assert!(!rows.join("").contains("content of f.txt"));
        settle_preview(&mut app);
        let rows = draw_app(&mut app, 100, 30);
        assert!(rows.join("").contains("content of adir"));
        assert!(!rows.join("").contains("content of f.txt"));
    }

    #[test]
    fn dir_entry_shows_a_summary_including_unreadable_count() {
        let (_t, mut app) = dev_app();
        cursor_to(&mut app, "adir");
        settle_preview(&mut app);
        let rows = draw_app(&mut app, 100, 30);
        assert!(
            rows.iter().any(|r| r.contains("폴더 0개, 파일 1개")),
            "{rows:?}"
        );
        app.preview_runner = Arc::new(|_| Preview::Dir {
            files: 1,
            dirs: 1,
            total_size: 0,
            truncated: false,
            errors: 3,
        });
        cursor_to(&mut app, "bdir");
        settle_preview(&mut app);
        let rows = draw_app(&mut app, 100, 30);
        assert!(rows.iter().any(|r| r.contains("읽지 못함 3개")), "{rows:?}");
    }

    #[test]
    fn parent_entry_has_nothing_to_preview() {
        let (_t, mut app) = dev_app();
        let log = counting_runner(&mut app);
        for _ in 0..3 {
            app.tick();
        }
        assert!(log.lock().unwrap().is_empty(), "cursor starts on '..'");
        assert!(!app.preview_pending());
        assert!(app.preview_shown().is_none());
    }

    #[test]
    fn opening_the_trash_view_clears_the_preview_and_computes_no_more() {
        let (_t, mut app, _fake) = fixture_trash();
        app.set_mode(Mode::Dev);
        app.preview_debounce = Duration::ZERO;
        let log = counting_runner(&mut app);
        cursor_to(&mut app, "f.txt");
        settle_preview(&mut app);
        assert_eq!(*log.lock().unwrap(), ["f.txt"]);
        let rows = draw_app(&mut app, 100, 30);
        assert!(rows.join("").contains("content of f.txt"), "{rows:?}");

        alt_f8(&mut app);
        assert!(app.trash_views[0].is_some(), "trash view really opened");
        wait_idle(&mut app);
        for _ in 0..5 {
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.trash_views[0].is_some());
        assert!(!app.preview_pending());
        assert!(app.preview_shown().is_none());
        assert!(app.preview.shown.is_none(), "cleared, not just hidden");
        let rows = draw_app(&mut app, 100, 30);
        assert!(!rows.join("").contains("content of f.txt"), "{rows:?}");
        assert_eq!(*log.lock().unwrap(), ["f.txt"], "no new runner call");
    }

    #[test]
    fn preview_refreshes_after_the_panel_reloads() {
        let (t, mut app) = dev_app();
        fs::write(t.path().join("f.txt"), "version1").unwrap();
        cursor_to(&mut app, "f.txt");
        settle_preview(&mut app);
        let rows = draw_app(&mut app, 100, 30);
        assert!(rows.join("").contains("version1"));
        fs::write(t.path().join("f.txt"), "version2").unwrap();
        app.reload_panel(0, Some(OsString::from("f.txt")));
        settle(&mut app);
        settle_preview(&mut app);
        let start = Instant::now();
        loop {
            let rows = draw_app(&mut app, 100, 30);
            if rows.join("").contains("version2") {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "{rows:?}");
            app.tick();
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    // ---- HDIR-26/27/28/29: extension associations ----

    mod assoc_run {
        use super::*;
        use crate::launcher::Launcher;
        use std::path::Path;

        #[derive(Default)]
        struct Fake {
            log: Arc<Mutex<Vec<String>>>,
            fail_run: Mutex<Option<String>>,
            fail_spawn: Mutex<Option<String>>,
            spawn_delay: Mutex<Option<Duration>>,
            exit: Mutex<Option<i32>>,
        }

        fn line(kind: &str, argv: &[OsString], cwd: &Path) -> String {
            let a: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
            format!("{kind} {} @{}", a.join("|"), cwd.display())
        }

        impl Launcher for Fake {
            fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
                self.log.lock().unwrap().push(line("run", argv, cwd));
                self.fail_run.lock().unwrap().clone().map_or(Ok(()), Err)
            }
            fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
                let delay = *self.spawn_delay.lock().unwrap();
                if let Some(d) = delay {
                    std::thread::sleep(d);
                }
                self.log.lock().unwrap().push(line("spawn", argv, cwd));
                self.fail_spawn.lock().unwrap().clone().map_or(Ok(()), Err)
            }
            fn spawn_watched(
                &self,
                argv: &[OsString],
                cwd: &Path,
                on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
            ) -> Result<(), String> {
                self.spawn_detached(argv, cwd)?;
                let code = *self.exit.lock().unwrap();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(50));
                    on_exit(code);
                });
                Ok(())
            }
            fn wait_key(&self) {
                self.log.lock().unwrap().push("wait_key".into());
            }
        }

        #[cfg_attr(windows, allow(dead_code))]
        struct Env {
            _t: TempDir,
            _cfg: TempDir,
            app: App,
            log: Arc<Mutex<Vec<String>>>,
            fake: Arc<Fake>,
        }

        fn env(rules: &str) -> Env {
            let (t, mut app) = fixture();
            let cfg = config_with(rules);
            app.configure(Some(cfg.path().to_path_buf()), Some("truecolor"));
            let fake = Arc::new(Fake::default());
            let log = Arc::clone(&fake.log);
            app.launcher = fake.clone();
            cursor_to(&mut app, "f.txt");
            Env {
                _t: t,
                _cfg: cfg,
                app,
                log,
                fake,
            }
        }

        const CAT: &str = "[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\n";

        #[cfg_attr(windows, allow(dead_code))]
        fn run_pending_logged(e: &mut Env) {
            let l = Arc::clone(&e.log);
            e.app.run_pending(move |f| {
                l.lock().unwrap().push("suspend".into());
                let r = f();
                l.lock().unwrap().push("resume".into());
                Ok(r)
            });
        }

        fn log(e: &Env) -> Vec<String> {
            e.log.lock().unwrap().clone()
        }

        fn tick_until(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
            let start = Instant::now();
            while !done(app) {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "timed out: {what}"
                );
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[cfg(unix)]
        #[test]
        fn enter_runs_a_foreground_rule_suspended_in_the_panel_cwd() {
            let mut e = env(CAT);
            press(&mut e.app, KeyCode::Enter);
            assert!(e.app.has_pending_run(), "queued for the main loop");
            assert!(log(&e).is_empty(), "nothing runs before the suspend");
            run_pending_logged(&mut e);
            let got = log(&e);
            assert_eq!(got.len(), 3, "{got:?}");
            assert_eq!(got[0], "suspend");
            let cwd = e.app.panels[0].cwd.display().to_string();
            assert!(
                got[1].starts_with("run ")
                    && got[1].contains("|-c|cat \"$1\"|hdir|")
                    && got[1].contains(&format!("{cwd}/f.txt|{cwd}|f @{cwd}")),
                "{got:?}"
            );
            assert_eq!(got[2], "resume");
            assert!(!e.app.has_pending_run());
            assert_eq!(e.app.status.as_deref(), Some("실행 완료: f.txt"));
        }

        #[cfg(unix)]
        #[test]
        fn wait_rule_reads_a_key_inside_the_suspension() {
            let mut e = env(&format!("{CAT}wait = true\n"));
            press(&mut e.app, KeyCode::Enter);
            run_pending_logged(&mut e);
            let got = log(&e);
            assert_eq!(got.len(), 4, "{got:?}");
            assert_eq!(got[0], "suspend");
            assert!(got[1].starts_with("run "));
            assert_eq!(got[2], "wait_key");
            assert_eq!(got[3], "resume");
        }

        #[cfg(unix)]
        #[test]
        fn background_rule_spawns_at_once_and_never_suspends() {
            let mut e = env(&format!("{CAT}background = true\n"));
            press(&mut e.app, KeyCode::Enter);
            assert!(!e.app.has_pending_run());
            tick_until(&mut e.app, "status", |a| {
                a.status.as_deref() == Some("실행: f.txt")
            });
            let got = log(&e);
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(got[0].starts_with("spawn ") && got[0].contains("cat \"$1\""));
        }

        #[cfg(unix)]
        #[test]
        fn foreground_failure_and_spawn_failure_report_cmd_and_reason() {
            let mut e = env(CAT);
            *e.fake.fail_run.lock().unwrap() = Some("종료 코드 1".into());
            press(&mut e.app, KeyCode::Enter);
            run_pending_logged(&mut e);
            assert_eq!(e.app.status.as_deref(), Some("오류: cat {}: 종료 코드 1"));
            let mut e = env(&format!("{CAT}background = true\n"));
            *e.fake.fail_spawn.lock().unwrap() = Some("boom".into());
            press(&mut e.app, KeyCode::Enter);
            tick_until(&mut e.app, "error", |a| {
                a.status.as_deref() == Some("오류: cat {}: boom")
            });
        }

        #[cfg(unix)]
        #[test]
        fn terminal_failure_on_resume_is_reported() {
            let mut e = env(CAT);
            press(&mut e.app, KeyCode::Enter);
            e.app
                .run_pending(|_| Err(std::io::Error::other("tty gone")));
            assert!(e.app.status.as_deref().unwrap().contains("tty gone"));
        }

        #[test]
        fn no_rule_text_opens_the_viewer_without_launching() {
            let mut e = env("");
            e.app.text_probe = Arc::new(|_| Ok(true));
            press(&mut e.app, KeyCode::Enter);
            tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());
            assert!(log(&e).is_empty() && !e.app.has_pending_run());
        }

        #[test]
        fn real_probe_treats_utf8_as_text_and_nul_bytes_as_binary() {
            let mut e = env("");
            press(&mut e.app, KeyCode::Enter); // f.txt = "x"
            tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());

            let mut e = env("");
            let root = e.app.panels[0].cwd.clone();
            fs::write(root.join("blob.bin"), [0u8, 159, 146, 150, 0, 1, 2]).unwrap();
            e.app.reload_panel(0, None);
            settle(&mut e.app);
            cursor_to(&mut e.app, "blob.bin");
            press(&mut e.app, KeyCode::Enter);
            let l = Arc::clone(&e.log);
            tick_until(&mut e.app, "spawn", move |a| {
                !l.lock().unwrap().is_empty() && a.status.is_some()
            });
            assert!(e.app.viewer.is_none());
        }

        #[cfg(unix)]
        #[test]
        fn no_rule_binary_goes_to_the_system_opener_in_the_background() {
            let mut e = env("");
            e.app.text_probe = Arc::new(|_| Ok(false));
            press(&mut e.app, KeyCode::Enter);
            let l = Arc::clone(&e.log);
            tick_until(&mut e.app, "spawn", move |a| {
                !l.lock().unwrap().is_empty() && a.status.is_some()
            });
            let got = log(&e);
            let cwd = e.app.panels[0].cwd.display().to_string();
            assert_eq!(
                got,
                vec![format!(
                    "spawn {}|{cwd}/f.txt @{cwd}",
                    crate::assoc::system_opener()
                )]
            );
            assert!(e.app.viewer.is_none() && !e.app.has_pending_run());
            assert_eq!(e.app.status.as_deref(), Some("실행: f.txt"));
        }

        #[cfg(unix)]
        #[test]
        fn system_opener_spawn_failure_reports_error() {
            let mut e = env("");
            e.app.text_probe = Arc::new(|_| Ok(false));
            *e.fake.fail_spawn.lock().unwrap() = Some("no such file".into());
            press(&mut e.app, KeyCode::Enter);
            let want = format!("오류: {}: no such file", crate::assoc::system_opener());
            tick_until(&mut e.app, "error", |a| a.status.as_deref() == Some(&want));
        }

        #[test]
        fn text_probe_does_not_block_the_ui_thread() {
            let mut e = env("");
            let (tx, rx) = mpsc::channel::<()>();
            let rx = Mutex::new(rx);
            e.app.text_probe = Arc::new(move |_| {
                let _ = rx.lock().unwrap().recv();
                Ok(true)
            });
            press(&mut e.app, KeyCode::Enter); // returns while the probe waits
            assert!(e.app.viewer.is_none());
            tx.send(()).unwrap();
            tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());
        }

        #[test]
        fn enter_on_directories_never_launches() {
            let mut e = env(CAT);
            cursor_to(&mut e.app, "adir");
            press(&mut e.app, KeyCode::Enter);
            settle(&mut e.app);
            assert!(log(&e).is_empty() && !e.app.has_pending_run());
        }

        #[cfg(windows)]
        #[test]
        fn windows_rule_runs_through_powershell() {
            let mut e = env(CAT);
            press(&mut e.app, KeyCode::Enter);
            assert!(e.app.has_pending_run(), "{:?}", e.app.status);
        }

        #[cfg(windows)]
        #[test]
        fn windows_system_opener_is_explorer() {
            let mut e = env("");
            e.app.text_probe = Arc::new(|_| Ok(false));
            press(&mut e.app, KeyCode::Enter);
            let l = Arc::clone(&e.log);
            tick_until(&mut e.app, "spawn", move |a| {
                !l.lock().unwrap().is_empty() && a.status.is_some()
            });
            assert!(
                log(&e)[0].starts_with("spawn explorer.exe|"),
                "{:?}",
                log(&e)
            );
        }

        // ---- review fixes: stale probes, probe errors, special files, bg spawn ----

        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AO};

        #[cfg(unix)]
        fn add_file(e: &mut Env, name: &str) {
            let root = e.app.panels[0].cwd.clone();
            fs::write(root.join(name), "y").unwrap();
            e.app.reload_panel(0, None);
            settle(&mut e.app);
        }

        const BG: &str = "[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\nbackground = true\n";

        #[test]
        fn a_refused_background_rule_says_why() {
            let mut e = env(BG);
            *e.fake.exit.lock().unwrap() = Some(assoc::GUARD_BATCH);
            press(&mut e.app, KeyCode::Enter);
            let why = assoc::guard_msg(assoc::GUARD_BATCH).unwrap();
            tick_until(&mut e.app, "the reason", |a| {
                a.status.as_deref().is_some_and(|s| s.contains(why))
            });
        }

        /// The fake never runs the script, so nothing but the app removes it.
        #[cfg(windows)]
        #[test]
        fn a_script_that_did_not_run_is_removed() {
            let script = |e: &Env| {
                let l = log(e).into_iter().find(|l| l.contains(".ps1")).unwrap();
                let p = l.split('|').find(|p| p.ends_with(".ps1")).unwrap();
                PathBuf::from(p)
            };
            let gone = |p: PathBuf| {
                let end = Instant::now() + Duration::from_secs(5);
                while p.exists() {
                    assert!(Instant::now() < end, "{p:?} is left");
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let mut e = env(CAT);
            press(&mut e.app, KeyCode::Enter);
            run_pending_logged(&mut e);
            gone(script(&e));
            for fail in [None, Some("no program".to_string())] {
                let mut e = env(BG);
                *e.fake.fail_spawn.lock().unwrap() = fail;
                press(&mut e.app, KeyCode::Enter);
                tick_until(&mut e.app, "spawn", |a| a.status.is_some());
                gone(script(&e));
            }
        }

        fn quiet_ticks(app: &mut App) {
            for _ in 0..40 {
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// A probe that blocks for `f.txt` until `open` is set (text), and
        /// answers `Ok(false)` at once for any other file.
        fn gated_probe(
            open: &Arc<AtomicBool>,
            calls: &Arc<std::sync::atomic::AtomicUsize>,
        ) -> TextProbe {
            let (open, calls) = (Arc::clone(open), Arc::clone(calls));
            Arc::new(move |p| {
                calls.fetch_add(1, AO::SeqCst);
                if p.file_name().is_some_and(|n| n == "f.txt") {
                    while !open.load(AO::SeqCst) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    return Ok(true);
                }
                Ok(false)
            })
        }

        #[cfg(unix)]
        #[test]
        fn stale_probe_is_ignored_after_a_newer_enter() {
            let mut e = env("");
            add_file(&mut e, "g.txt");
            let (open, calls) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicUsize::new(0)),
            );
            e.app.text_probe = gated_probe(&open, &calls);
            cursor_to(&mut e.app, "f.txt");
            press(&mut e.app, KeyCode::Enter); // A pending
            cursor_to(&mut e.app, "g.txt");
            press(&mut e.app, KeyCode::Enter); // B supersedes A
            open.store(true, AO::SeqCst); // release A
            let l = Arc::clone(&e.log);
            tick_until(&mut e.app, "B spawn", move |_| {
                !l.lock().unwrap().is_empty()
            });
            quiet_ticks(&mut e.app);
            assert!(e.app.viewer.is_none(), "A's text result must be dropped");
            let got = log(&e);
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(got[0].contains("g.txt"), "{got:?}");
        }

        #[test]
        fn stale_probe_is_ignored_after_a_screen_opened_and_closed() {
            let mut e = env("");
            let (open, calls) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicUsize::new(0)),
            );
            e.app.text_probe = gated_probe(&open, &calls);
            press(&mut e.app, KeyCode::Enter); // A pending
            press(&mut e.app, KeyCode::F(1));
            assert!(e.app.screen.is_some());
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.screen.is_none());
            open.store(true, AO::SeqCst);
            quiet_ticks(&mut e.app);
            assert!(e.app.viewer.is_none() && log(&e).is_empty());
        }

        #[test]
        fn stale_probe_is_ignored_after_tab() {
            let mut e = env("");
            let (open, calls) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicUsize::new(0)),
            );
            e.app.text_probe = gated_probe(&open, &calls);
            press(&mut e.app, KeyCode::Enter);
            press(&mut e.app, KeyCode::Tab);
            press(&mut e.app, KeyCode::Tab);
            open.store(true, AO::SeqCst);
            quiet_ticks(&mut e.app);
            assert!(e.app.viewer.is_none() && log(&e).is_empty());
        }

        fn status_starts(e: &mut Env, prefix: &str) {
            let prefix = prefix.to_string();
            tick_until(&mut e.app, "probe error", move |a| {
                a.status.as_deref().is_some_and(|s| s.starts_with(&prefix))
            });
            assert!(e.app.viewer.is_none() && log(e).is_empty());
            assert!(!e.app.has_pending_run());
        }

        #[test]
        fn vanished_file_reports_an_error_instead_of_opening() {
            let mut e = env("");
            let root = e.app.panels[0].cwd.clone();
            fs::remove_file(root.join("f.txt")).unwrap();
            press(&mut e.app, KeyCode::Enter);
            status_starts(&mut e, "오류: f.txt: ");
        }

        #[cfg(unix)]
        #[test]
        fn unreadable_file_reports_an_error_instead_of_opening() {
            use std::os::unix::fs::PermissionsExt;
            let mut e = env("");
            let root = e.app.panels[0].cwd.clone();
            let f = root.join("f.txt");
            fs::set_permissions(&f, fs::Permissions::from_mode(0o000)).unwrap();
            if fs::File::open(&f).is_ok() {
                return; // running as root: cannot make it unreadable
            }
            press(&mut e.app, KeyCode::Enter);
            status_starts(&mut e, "오류: f.txt: ");
        }

        #[cfg(unix)]
        #[test]
        fn broken_symlink_reports_an_error_instead_of_opening() {
            let mut e = env("");
            let root = e.app.panels[0].cwd.clone();
            std::os::unix::fs::symlink(root.join("nowhere"), root.join("dangling.txt")).unwrap();
            e.app.reload_panel(0, None);
            settle(&mut e.app);
            cursor_to(&mut e.app, "dangling.txt");
            press(&mut e.app, KeyCode::Enter);
            status_starts(&mut e, "오류: dangling.txt: ");
        }

        #[cfg(unix)]
        #[test]
        fn fifo_is_rejected_without_a_blocking_read() {
            let mut e = env("");
            let root = e.app.panels[0].cwd.clone();
            let fifo = root.join("pipe");
            let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            e.app.reload_panel(0, None);
            settle(&mut e.app);
            cursor_to(&mut e.app, "pipe");
            press(&mut e.app, KeyCode::Enter);
            tick_until(&mut e.app, "special", |a| {
                a.status.as_deref() == Some("특수 파일은 열 수 없음")
            });
            assert!(e.app.viewer.is_none() && log(&e).is_empty());
        }

        #[test]
        fn probe_spam_keeps_one_in_flight_and_at_most_two_runs() {
            let mut e = env("");
            let (open, calls) = (
                Arc::new(AtomicBool::new(false)),
                Arc::new(AtomicUsize::new(0)),
            );
            e.app.text_probe = gated_probe(&open, &calls);
            for _ in 0..10 {
                press(&mut e.app, KeyCode::Enter);
            }
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(calls.load(AO::SeqCst), 1, "one probe in flight");
            open.store(true, AO::SeqCst);
            tick_until(&mut e.app, "viewer", |a| a.viewer.is_some());
            quiet_ticks(&mut e.app);
            assert!(calls.load(AO::SeqCst) <= 2, "{}", calls.load(AO::SeqCst));
        }

        #[cfg(unix)]
        #[test]
        fn background_spawn_does_not_block_the_ui_thread() {
            let mut e = env(&format!("{CAT}background = true\n"));
            *e.fake.spawn_delay.lock().unwrap() = Some(Duration::from_millis(600));
            let t0 = Instant::now();
            press(&mut e.app, KeyCode::Enter);
            press(&mut e.app, KeyCode::Down);
            assert!(t0.elapsed() < Duration::from_millis(300), "UI blocked");
            tick_until(&mut e.app, "status", |a| {
                a.status.as_deref() == Some("실행: f.txt")
            });
        }

        // ---- open-with menu ----

        const TWO: &str = "[[assoc]]\next = [\"txt\"]\ncmd = \"cat {}\"\nname = \"Cat\"\n[[assoc]]\nglob = \"f.*\"\ncmd = \"less {}\"\n";

        #[test]
        fn ctrl_o_and_shift_enter_open_the_open_with_menu() {
            for (code, mods) in [
                (KeyCode::Char('o'), KeyModifiers::CONTROL),
                (KeyCode::Enter, KeyModifiers::SHIFT),
            ] {
                let mut e = env(TWO);
                press_mods(&mut e.app, code, mods);
                let open = e.app.menu.as_ref().expect("menu open");
                assert_eq!(
                    open.menu.items,
                    ["less {}", "Cat", "시스템 기본 프로그램", "뷰어(F3)"]
                );
            }
        }

        #[test]
        fn open_with_without_rules_lists_system_and_viewer_only() {
            let mut e = env("");
            press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
            assert_eq!(
                e.app.menu.as_ref().unwrap().menu.items,
                ["시스템 기본 프로그램", "뷰어(F3)"]
            );
        }

        #[cfg(unix)]
        #[test]
        fn open_with_runs_the_chosen_rule() {
            let mut e = env(TWO);
            press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
            press(&mut e.app, KeyCode::Down); // "Cat"
            press(&mut e.app, KeyCode::Enter);
            assert!(e.app.menu.is_none());
            run_pending_logged(&mut e);
            let got = log(&e);
            assert!(got[1].contains("|-c|cat \"$1\"|"), "{got:?}");
        }

        #[cfg(unix)]
        #[test]
        fn open_with_system_and_viewer_choices() {
            let mut e = env(TWO);
            press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
            press(&mut e.app, KeyCode::Down);
            press(&mut e.app, KeyCode::Down); // system
            press(&mut e.app, KeyCode::Enter);
            let l = Arc::clone(&e.log);
            tick_until(&mut e.app, "spawn", move |_| !l.lock().unwrap().is_empty());
            let got = log(&e);
            assert_eq!(got.len(), 1, "{got:?}");
            assert!(got[0].starts_with(&format!("spawn {}|", crate::assoc::system_opener())));

            let mut e = env(TWO);
            press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
            for _ in 0..3 {
                press(&mut e.app, KeyCode::Down); // viewer
            }
            press(&mut e.app, KeyCode::Enter);
            assert!(e.app.viewer.is_some() && log(&e).is_empty());
        }

        #[test]
        fn open_with_esc_cancels_and_dirs_are_refused() {
            let mut e = env(TWO);
            press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
            press(&mut e.app, KeyCode::Esc);
            assert!(e.app.menu.is_none() && !e.app.has_pending_run());
            cursor_to(&mut e.app, "adir");
            press_mods(&mut e.app, KeyCode::Char('o'), KeyModifiers::CONTROL);
            assert!(e.app.menu.is_none());
            assert_eq!(e.app.status.as_deref(), Some("파일을 선택하세요"));
        }

        #[test]
        fn f9_menu_has_the_open_with_item() {
            let mut e = env(TWO);
            e.app.open_main_menu();
            pick(&mut e.app, "연결 프로그램 선택");
            assert_eq!(e.app.menu.as_ref().unwrap().menu.items.len(), 4);
        }
    }
    // ---- HDIR-31/32: command line, cwd on exit ----

    mod cmdline_run {
        use super::*;
        use crate::launcher::Launcher;
        use std::sync::Mutex;

        struct ShellFake {
            log: Mutex<Vec<String>>,
            result: Mutex<Result<i32, String>>,
        }

        impl Launcher for ShellFake {
            fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                unreachable!("command line uses run_shell")
            }
            fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                Ok(())
            }
            fn wait_key(&self) {
                self.log.lock().unwrap().push("wait_key".into());
            }
            fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
                let a: Vec<_> = argv.iter().map(|a| a.to_string_lossy()).collect();
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("shell {} @{}", a.join("|"), cwd.display()));
                self.result.lock().unwrap().clone()
            }
            fn wait_key_after(&self, code: i32) {
                self.log.lock().unwrap().push(format!("wait_key {code}"));
            }
        }

        fn env() -> (TempDir, App, Arc<ShellFake>) {
            let (t, mut app) = fixture();
            fs::create_dir(t.path().join("한글 dir")).unwrap();
            fs::create_dir(t.path().join("adir/sub")).unwrap();
            let fake = Arc::new(ShellFake {
                log: Mutex::new(Vec::new()),
                result: Mutex::new(Ok(0)),
            });
            app.launcher = fake.clone();
            app.shell_path = OsString::from("/bin/zsh");
            app.home_dir = Some(app.panels[0].cwd.join("bdir"));
            (t, app, fake)
        }

        fn submit(app: &mut App, cmd: &str) {
            press(app, KeyCode::Char(':'));
            type_str(app, cmd);
            press(app, KeyCode::Enter);
        }

        fn log(f: &ShellFake) -> Vec<String> {
            f.log.lock().unwrap().clone()
        }

        fn run_logged(app: &mut App, f: &Arc<ShellFake>) {
            let f = Arc::clone(f);
            app.run_shell(move |run| {
                f.log.lock().unwrap().push("suspend".into());
                let r = run();
                f.log.lock().unwrap().push("resume".into());
                Ok(r)
            });
        }

        #[test]
        fn colon_opens_and_esc_closes_without_side_effects() {
            let (_t, mut app, _f) = env();
            press(&mut app, KeyCode::Char(':'));
            assert!(app.cmdline.is_some());
            type_str(&mut app, "q");
            assert!(app.running, "keys are text while the line is open");
            assert_eq!(app.cmdline.as_ref().unwrap().value, "q");
            press(&mut app, KeyCode::Esc);
            assert!(app.cmdline.is_none() && !app.has_pending_shell());
            assert!(app.running);
        }

        #[test]
        fn cd_relative_is_internal_and_async() {
            let (_t, mut app, f) = env();
            let root = app.panels[0].cwd.clone();
            submit(&mut app, "cd adir");
            assert!(app.cmdline.is_none() && !app.has_pending_shell());
            assert!(app.panels[0].loading.is_some());
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.join("adir"));
            assert!(log(&f).is_empty());
        }

        #[test]
        fn cd_dash_goes_back_and_dotdot_works() {
            let (_t, mut app, _f) = env();
            let root = app.panels[0].cwd.clone();
            submit(&mut app, "cd adir/sub");
            settle(&mut app);
            submit(&mut app, "cd ../..");
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.as_path());
            submit(&mut app, "cd -");
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.join("adir/sub"));
            submit(&mut app, "cd -");
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.as_path(), "toggles");
        }

        #[test]
        fn cd_dash_without_previous_reports() {
            let (_t, mut app, _f) = env();
            let root = app.panels[0].cwd.clone();
            submit(&mut app, "cd -");
            assert_eq!(app.status.as_deref(), Some("이전 디렉터리 없음"));
            assert_eq!(app.panels[0].cwd, root.as_path());
        }

        #[test]
        fn cd_home_and_tilde_use_home_dir() {
            let (_t, mut app, _f) = env();
            let root = app.panels[0].cwd.clone();
            submit(&mut app, "cd");
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.join("bdir"));
            submit(&mut app, "cd ~/../adir");
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.join("adir"));
            app.home_dir = None;
            submit(&mut app, "cd");
            assert_eq!(app.status.as_deref(), Some("홈 디렉터리를 알 수 없음"));
        }

        #[test]
        fn cd_quoted_korean_name_with_space() {
            let (_t, mut app, _f) = env();
            let root = app.panels[0].cwd.clone();
            submit(&mut app, "cd \"한글 dir\"");
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.join("한글 dir"));
        }

        #[test]
        fn cd_to_missing_dir_shows_error_and_stays() {
            let (_t, mut app, _f) = env();
            let root = app.panels[0].cwd.clone();
            submit(&mut app, "cd nope");
            settle(&mut app);
            assert_eq!(app.panels[0].cwd, root.as_path());
            assert!(app.status.is_some(), "error surfaced");
        }

        #[test]
        fn cd_acts_on_the_active_panel_only() {
            let (_t, mut app, _f) = env();
            let root = app.panels[0].cwd.clone();
            press(&mut app, KeyCode::Tab);
            submit(&mut app, "cd adir");
            settle(&mut app);
            assert_eq!(app.panels[1].cwd, root.join("adir"));
            assert_eq!(app.panels[0].cwd, root.as_path());
        }

        #[cfg(unix)]
        #[test]
        fn other_commands_suspend_run_in_the_shell_and_reload() {
            let (_t, mut app, f) = env();
            let root = app.panels[0].cwd.clone();
            submit(&mut app, "ls -la && echo 한글");
            assert!(app.has_pending_shell());
            assert!(log(&f).is_empty(), "nothing runs before the suspend");
            run_logged(&mut app, &f);
            let cwd = root.display();
            assert_eq!(
                log(&f),
                [
                    "suspend".to_string(),
                    format!("shell /bin/zsh|-c|ls -la && echo 한글 @{cwd}"),
                    "wait_key 0".to_string(),
                    "resume".to_string(),
                ]
            );
            assert!(!app.has_pending_shell());
            assert!(app.panels.iter().all(|p| p.loading.is_some()), "reloaded");
            assert_eq!(
                app.status.as_deref(),
                Some("종료 코드 0: ls -la && echo 한글")
            );
        }

        #[cfg(unix)]
        #[test]
        fn exit_code_and_launch_failure_show_in_status() {
            let (_t, mut app, f) = env();
            *f.result.lock().unwrap() = Ok(3);
            submit(&mut app, "false");
            run_logged(&mut app, &f);
            assert_eq!(app.status.as_deref(), Some("종료 코드 3: false"));
            *f.result.lock().unwrap() = Err("no such shell".into());
            submit(&mut app, "x");
            run_logged(&mut app, &f);
            assert_eq!(app.status.as_deref(), Some("오류: x: no such shell"));
            assert!(!log(&f).iter().any(|l| l == "wait_key -1"));
        }

        #[cfg(unix)]
        #[test]
        fn command_runs_in_the_active_panels_cwd() {
            let (_t, mut app, f) = env();
            let root = app.panels[0].cwd.clone();
            press(&mut app, KeyCode::Tab);
            submit(&mut app, "cd adir");
            settle(&mut app);
            submit(&mut app, "pwd");
            run_logged(&mut app, &f);
            let want = format!("shell /bin/zsh|-c|pwd @{}", root.join("adir").display());
            assert!(log(&f).contains(&want), "{:?}", log(&f));
        }

        #[test]
        fn a_powershell_command_line_runs_with_dash_command() {
            let (_t, mut app, f) = env();
            app.shell_path = OsString::from("pwsh");
            submit(&mut app, "Get-ChildItem");
            assert!(app.has_pending_shell());
            run_logged(&mut app, &f);
            let got = log(&f);
            assert!(
                got.iter()
                    .any(|l| l.starts_with("shell pwsh|-NoProfile|-Command|Get-ChildItem @")),
                "{got:?}"
            );
        }

        #[test]
        fn history_up_down_dedup() {
            let (_t, mut app, _f) = env();
            submit(&mut app, "cd adir");
            settle(&mut app);
            submit(&mut app, "cd adir");
            settle(&mut app);
            submit(&mut app, "cd -");
            settle(&mut app);
            press(&mut app, KeyCode::Char(':'));
            press(&mut app, KeyCode::Up);
            assert_eq!(app.cmdline.as_ref().unwrap().value, "cd -");
            press(&mut app, KeyCode::Up);
            assert_eq!(app.cmdline.as_ref().unwrap().value, "cd adir");
            press(&mut app, KeyCode::Up);
            assert_eq!(app.cmdline.as_ref().unwrap().value, "cd adir");
            press(&mut app, KeyCode::Down);
            assert_eq!(app.cmdline.as_ref().unwrap().value, "cd -");
        }

        #[test]
        fn blank_line_just_closes() {
            let (_t, mut app, _f) = env();
            submit(&mut app, "   ");
            assert!(app.cmdline.is_none() && !app.has_pending_shell());
            assert!(app.panels[0].loading.is_none());
        }

        #[test]
        fn dev_mode_shows_the_line_in_the_command_row() {
            let (_t, mut app, _f) = env();
            app.set_mode(Mode::Dev);
            press(&mut app, KeyCode::Char(':'));
            type_str(&mut app, "ls 한");
            let rows = draw_app(&mut app, 100, 30);
            assert!(rows[27].starts_with("> ls 한"), "{:?}", rows[27]);
            let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
            t.draw(|f| app.draw(f)).unwrap();
            let pos = t.get_cursor_position().unwrap();
            assert_eq!((pos.x, pos.y), (2 + 3 + 2, 27), "wide char counts 2 cells");
        }

        #[test]
        fn classic_mode_shows_the_line_on_the_status_row() {
            let (_t, mut app, _f) = env();
            press(&mut app, KeyCode::Char(':'));
            type_str(&mut app, "ls");
            let rows = draw_app(&mut app, 100, 30);
            assert!(rows[28].trim_start().starts_with(": ls"), "{:?}", rows[28]);
        }

        #[test]
        fn quit_keys_decide_whether_the_cwd_is_written() {
            for (code, mods, cd) in [
                (KeyCode::F(10), KeyModifiers::NONE, true),
                (KeyCode::Char('q'), KeyModifiers::NONE, true),
                (KeyCode::F(10), KeyModifiers::SHIFT, false),
                (KeyCode::Char('x'), KeyModifiers::CONTROL, false),
            ] {
                let (_t, mut app, _f) = env();
                press_mods(&mut app, code, mods);
                assert!(!app.running, "{code:?}");
                assert_eq!(app.cd_on_exit, cd, "{code:?} {mods:?}");
            }
        }

        #[test]
        fn quit_from_the_trash_view_keeps_the_same_rules() {
            let (_t, mut app, _f) = env();
            app.trash_views[0] = Some(TrashView::new(app.panels[0].cwd.clone()));
            press_mods(&mut app, KeyCode::F(10), KeyModifiers::SHIFT);
            assert!(!app.running && !app.cd_on_exit);
        }
    }

    // ---- HDIR-35/37/43/44: ssh panels ----

    #[cfg(unix)]
    mod ssh_panels {
        use super::*;
        use crate::config::Mode;
        use crate::remote::{check_argv, master_argv};
        use crate::servers::ServerConfig;
        use crate::session::{CmdOutput, disconnected_msg};
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FakeSsh {
            master_up: AtomicBool,
            auth_ok: AtomicBool,
            down: AtomicBool,
            interactive: Mutex<Vec<Vec<String>>>,
            checks: Mutex<usize>,
            /// Held by a test to make every remote listing hang.
            list_gate: Mutex<()>,
            tree: HashMap<&'static str, Vec<(&'static str, &'static str)>>,
            /// Every ssh/scp argv that is not a master check or `ssh -V`.
            calls: Mutex<Vec<Vec<String>>>,
            /// Tests script answers here; `None` falls through to the defaults.
            hook: Mutex<Option<Hook>>,
            /// What `printf "$HOME"` answers.
            home: Mutex<String>,
        }

        type Hook = Box<dyn Fn(&[String]) -> Option<CmdOutput> + Send + Sync>;

        impl FakeSsh {
            fn new(master_up: bool) -> Arc<Self> {
                let mut tree = HashMap::new();
                tree.insert(
                    "/srv/data",
                    vec![("d", "sub"), ("f", "a.txt"), ("f", "한글 b.txt")],
                );
                tree.insert("/srv/data/sub", vec![("f", "deep.txt")]);
                tree.insert("/home/choi", vec![("d", "work")]);
                Arc::new(Self {
                    master_up: AtomicBool::new(master_up),
                    auth_ok: AtomicBool::new(true),
                    down: AtomicBool::new(false),
                    interactive: Mutex::new(Vec::new()),
                    checks: Mutex::new(0),
                    list_gate: Mutex::new(()),
                    tree,
                    calls: Mutex::new(Vec::new()),
                    hook: Mutex::new(None),
                    home: Mutex::new("/home/choi".into()),
                })
            }
        }

        fn out(code: i32, stdout: &str) -> CmdOutput {
            CmdOutput {
                code: Some(code),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            }
        }

        fn strs(argv: &[OsString]) -> Vec<String> {
            argv.iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        }

        impl Cmd for FakeSsh {
            fn run(&self, argv: &[OsString]) -> CmdOutput {
                let a = strs(argv);
                if a == ["ssh", "-V"] {
                    return CmdOutput {
                        code: Some(0),
                        stdout: Vec::new(),
                        stderr: b"OpenSSH_9.6p1\n".to_vec(),
                    };
                }
                if a.iter().any(|x| x == "-O") {
                    *self.checks.lock().unwrap() += 1;
                    return out(
                        if self.master_up.load(Ordering::SeqCst) {
                            0
                        } else {
                            255
                        },
                        "",
                    );
                }
                if self.down.load(Ordering::SeqCst) {
                    return out(255, "");
                }
                let i = a.iter().position(|s| s == "--").unwrap();
                let cmd = a.get(i + 2).map_or("", String::as_str);
                if cmd != "uname -s" {
                    self.calls.lock().unwrap().push(a.clone());
                }
                if let Some(h) = self.hook.lock().unwrap().as_ref()
                    && let Some(o) = h(&a)
                {
                    return o;
                }
                if a[0] == "scp" || a[0] == "pipe" {
                    return out(0, "");
                }
                if cmd == "uname -s" {
                    return out(0, "Linux\n");
                }
                if cmd.contains("\"$HOME\"") && !cmd.starts_with("cd -- ") {
                    return out(0, &format!("{}\0", self.home.lock().unwrap()));
                }
                if !cmd.starts_with("cd -- ") {
                    return out(0, ""); // mkdir, mv, rm, ... succeed by default
                }
                let dir = cmd
                    .strip_prefix("cd -- ")
                    .map(|r| r.split(" && ").next().unwrap().trim_matches('\''))
                    .unwrap();
                if cmd.contains("$PWD") {
                    let dir = if dir == "." || dir == "\"$HOME\"" {
                        "/home/choi"
                    } else {
                        dir
                    };
                    return out(0, &format!("{dir}\0"));
                }
                drop(self.list_gate.lock().unwrap()); // tests hold it to hang listings
                match self.tree.get(dir) {
                    Some(items) => {
                        let recs: String = items
                            .iter()
                            .map(|(k, n)| format!("{k}\t5\t1700000000.0\t644\t\t{n}\0"))
                            .collect();
                        out(0, &recs)
                    }
                    None => CmdOutput {
                        code: Some(1),
                        stdout: Vec::new(),
                        stderr: b"cd: no such directory\n".to_vec(),
                    },
                }
            }
            /// Answered as one `["pipe", from.., "|", to..]` argv (see
            /// `testutil::FakeCmd::run_pipe`).
            fn run_pipe(
                &self,
                from: &[OsString],
                to: &[OsString],
                _cancel: &AtomicBool,
            ) -> (CmdOutput, CmdOutput) {
                let mut all = vec![OsString::from("pipe")];
                all.extend(from.iter().cloned());
                all.push(OsString::from("|"));
                all.extend(to.iter().cloned());
                (out(0, ""), self.run(&all))
            }
            fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
                self.interactive.lock().unwrap().push(strs(argv));
                if self.auth_ok.load(Ordering::SeqCst) {
                    self.master_up.store(true, Ordering::SeqCst);
                    out(0, "")
                } else {
                    out(255, "")
                }
            }
        }

        /// Remote shell commands other than listings and path lookups.
        fn cmds(f: &FakeSsh) -> Vec<String> {
            f.calls
                .lock()
                .unwrap()
                .iter()
                .filter_map(|a| crate::testutil::remote_cmd(a).map(str::to_string))
                .filter(|c| !c.starts_with("cd -- "))
                .collect()
        }

        /// Every remote shell command, listings included.
        fn all_cmds(f: &FakeSsh) -> Vec<String> {
            f.calls
                .lock()
                .unwrap()
                .iter()
                .filter_map(|a| crate::testutil::remote_cmd(a).map(str::to_string))
                .collect()
        }

        fn script(f: &FakeSsh, h: impl Fn(&[String]) -> Option<CmdOutput> + Send + Sync + 'static) {
            *f.hook.lock().unwrap() = Some(Box::new(h));
        }

        fn env_with(master_up: bool) -> (TempDir, App, Arc<FakeSsh>) {
            let (t, mut app) = fixture();
            let fake = FakeSsh::new(master_up);
            app.cmd = fake.clone();
            app.control_path = t.path().join("cm/cm-%C");
            app.ssh_hosts = vec![SshHost {
                alias: "web".into(),
                hostname: Some("web.example.com".into()),
                user: Some("choi".into()),
                port: None,
                source: PathBuf::new(),
            }];
            app.settings.config.servers = vec![ServerConfig {
                name: Some("prod".into()),
                host: Some("prod-web".into()),
                path: Some("/srv/data".into()),
                theme: Some("mdir-red".into()),
                ..ServerConfig::default()
            }];
            (t, app, fake)
        }

        fn env() -> (TempDir, App, Arc<FakeSsh>) {
            env_with(true)
        }

        fn alt(app: &mut App, f: u8) {
            press_mods(app, KeyCode::F(f), KeyModifiers::ALT);
        }

        /// Tick until connecting and loading are over, or auth is needed.
        fn wait_remote(app: &mut App) {
            let start = Instant::now();
            while (app.is_connecting() || app.panels.iter().any(|p| p.loading.is_some()))
                && !app.has_pending_master()
            {
                assert!(start.elapsed() < Duration::from_secs(5), "remote timeout");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            app.tick();
        }

        fn run_master_ok(app: &mut App) {
            app.run_master(|f| Ok(f()));
        }

        /// Connect the right panel to "prod" (picker item 1) and make it active.
        fn connect_prod(app: &mut App) {
            alt(app, 2);
            press(app, KeyCode::Down);
            press(app, KeyCode::Enter);
            wait_remote(app);
        }

        fn names(app: &App, i: usize) -> Vec<String> {
            app.panels[i]
                .entries
                .iter()
                .map(|e| e.name.clone())
                .collect()
        }

        fn submit(app: &mut App, cmd: &str) {
            press(app, KeyCode::Char(':'));
            type_str(app, cmd);
            press(app, KeyCode::Enter);
        }

        #[test]
        fn ctrl_r_on_a_remote_panel_says_it_is_not_supported_yet() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            assert!(app.active_panel().location.is_remote());
            press_mods(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
            assert!(app.rename.is_none());
            assert_eq!(
                app.status.as_deref(),
                Some("원격 패널에서는 아직 지원하지 않음")
            );
        }

        #[test]
        fn ctrl_k_with_a_remote_panel_says_it_is_not_supported_yet() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            assert!(app.active_panel().location.is_remote());
            press_mods(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
            assert!(app.compare.is_none());
            assert_eq!(
                app.status.as_deref(),
                Some("원격 패널에서는 아직 지원하지 않음")
            );
            // the other panel remote while a local file is under the cursor
            app.status = None;
            press(&mut app, KeyCode::Tab);
            assert!(!app.active_panel().location.is_remote());
            press_mods(&mut app, KeyCode::Char('k'), KeyModifiers::CONTROL);
            assert!(app.compare.is_none());
            assert_eq!(
                app.status.as_deref(),
                Some("원격 패널에서는 아직 지원하지 않음")
            );
        }

        #[test]
        fn ctrl_y_with_a_remote_panel_says_it_is_not_supported_yet() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            assert!(app.active_panel().location.is_remote());
            press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
            assert!(app.dircmp.is_none());
            assert_eq!(
                app.status.as_deref(),
                Some("원격 패널에서는 아직 지원하지 않음")
            );
            // the other panel remote
            app.status = None;
            press(&mut app, KeyCode::Tab);
            assert!(!app.active_panel().location.is_remote());
            press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
            assert!(app.dircmp.is_none());
            assert_eq!(
                app.status.as_deref(),
                Some("원격 패널에서는 아직 지원하지 않음")
            );
        }

        #[test]
        fn alt_f1_opens_picker_with_local_and_servers() {
            let (_t, mut app, _f) = env();
            alt(&mut app, 1);
            let items = app.menu.as_ref().expect("picker").menu.items.clone();
            assert_eq!(items[0], "로컬");
            assert!(
                items[1].contains("prod") && items[1].contains("prod-web"),
                "{items:?}"
            );
            assert!(
                items[2].contains("web") && items[2].contains("web.example.com"),
                "{items:?}"
            );
            assert_eq!(items.len(), 3);
            press(&mut app, KeyCode::Esc);
            assert!(app.menu.is_none());
        }

        #[test]
        fn picking_a_server_connects_lists_and_activates_that_panel() {
            let (_t, mut app, f) = env();
            alt(&mut app, 2);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert!(app.is_connecting());
            wait_remote(&mut app);
            assert!(app.panels[1].location.is_remote());
            assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
            assert_eq!(names(&app, 1), vec!["..", "sub", "a.txt", "한글 b.txt"]);
            assert_eq!(app.active, 1);
            assert!(!app.panels[0].location.is_remote());
            assert!(f.interactive.lock().unwrap().is_empty(), "master was alive");
            assert!(*f.checks.lock().unwrap() >= 1);
        }

        #[test]
        fn server_without_start_path_opens_the_remote_home() {
            let (_t, mut app, _f) = env();
            alt(&mut app, 1);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down); // web
            press(&mut app, KeyCode::Enter);
            wait_remote(&mut app);
            assert_eq!(app.panels[0].cwd, PathBuf::from("/home/choi"));
            assert_eq!(names(&app, 0), vec!["..", "work"]);
        }

        #[test]
        fn dead_master_runs_ssh_interactively_then_connects() {
            let (_t, mut app, f) = env_with(false);
            alt(&mut app, 2);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            wait_remote(&mut app);
            assert!(app.has_pending_master());
            assert!(!app.panels[1].location.is_remote());
            run_master_ok(&mut app);
            assert!(!app.has_pending_master());
            wait_remote(&mut app);
            let t = SshTarget {
                host: "prod-web".into(),
                port: None,
                control_path: app.control_path.clone(),
            };
            assert_eq!(f.interactive.lock().unwrap()[0], strs(&master_argv(&t)));
            assert_eq!(strs(&check_argv(&t))[..3], ["ssh", "-O", "check"]);
            assert!(app.panels[1].location.is_remote());
            assert_eq!(names(&app, 1)[1], "sub");
        }

        #[test]
        fn two_panels_needing_auth_both_get_the_terminal_in_order() {
            let (_t, mut app, f) = env_with(false);
            alt(&mut app, 2); // right panel -> prod
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            alt(&mut app, 1); // left panel -> web
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            let start = Instant::now();
            while app.pending_master.len() < 2 {
                assert!(start.elapsed() < Duration::from_secs(5), "auth requests");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            run_master_ok(&mut app);
            assert!(
                app.has_pending_master(),
                "the second request is still queued"
            );
            run_master_ok(&mut app);
            assert!(!app.has_pending_master());
            wait_remote(&mut app);
            let hosts: Vec<String> = f
                .interactive
                .lock()
                .unwrap()
                .iter()
                .map(|a| a[a.len() - 1].clone())
                .collect();
            assert_eq!(hosts, vec!["prod-web", "web"], "in request order");
            assert!(app.panels[0].location.is_remote());
            assert!(app.panels[1].location.is_remote());
            assert!(!app.is_connecting());
        }

        #[test]
        fn leaving_a_hung_remote_listing_does_not_block_the_local_one() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            let gate = f.list_gate.lock().unwrap();
            app.reload_panel(1, None); // hangs on the gate
            std::thread::sleep(Duration::from_millis(50));
            submit(&mut app, "local");
            let start = Instant::now();
            while app.panels[1].loading.is_some() {
                assert!(
                    start.elapsed() < Duration::from_secs(3),
                    "local listing stuck behind the hung remote one"
                );
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(!app.panels[1].location.is_remote());
            assert!(!app.panels[1].entries.is_empty());
            drop(gate);
            std::thread::sleep(Duration::from_millis(100));
            app.tick();
            assert!(!app.panels[1].location.is_remote(), "old result is dropped");
            assert!(app.panels[1].error.is_none());
        }

        #[test]
        fn failed_auth_reports_and_keeps_the_panel_local() {
            let (_t, mut app, f) = env_with(false);
            f.auth_ok.store(false, Ordering::SeqCst);
            let before = app.panels[1].cwd.clone();
            alt(&mut app, 2);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            wait_remote(&mut app);
            run_master_ok(&mut app);
            wait_remote(&mut app);
            assert!(!app.is_connecting());
            assert!(
                app.status.as_deref().unwrap_or("").contains("연결 실패"),
                "{:?}",
                app.status
            );
            assert!(!app.panels[1].location.is_remote());
            assert_eq!(app.panels[1].cwd, before);
        }

        #[test]
        fn picking_local_returns_to_the_last_local_dir() {
            let (_t, mut app, _f) = env();
            let local = app.panels[1].cwd.clone();
            connect_prod(&mut app);
            alt(&mut app, 2);
            press(&mut app, KeyCode::Home); // 로컬
            press(&mut app, KeyCode::Enter);
            wait_remote(&mut app);
            assert!(!app.panels[1].location.is_remote());
            assert_eq!(app.panels[1].cwd, local);
            assert!(names(&app, 1).contains(&"f.txt".to_string()));
        }

        #[test]
        fn ssh_command_connects_the_active_panel_and_local_returns() {
            let (_t, mut app, _f) = env();
            let local = app.panels[0].cwd.clone();
            submit(&mut app, "ssh web:/srv/data/sub");
            wait_remote(&mut app);
            assert!(app.panels[0].location.is_remote());
            assert_eq!(app.panels[0].cwd, PathBuf::from("/srv/data/sub"));
            assert_eq!(names(&app, 0), vec!["..", "deep.txt"]);
            assert!(app.cmdline.is_none() && !app.has_pending_shell());
            submit(&mut app, "local");
            wait_remote(&mut app);
            assert!(!app.panels[0].location.is_remote());
            assert_eq!(app.panels[0].cwd, local);
        }

        #[test]
        fn ssh_command_uses_server_name_and_start_path() {
            let (_t, mut app, _f) = env();
            submit(&mut app, "ssh prod");
            wait_remote(&mut app);
            assert_eq!(app.panels[0].cwd, PathBuf::from("/srv/data"));
            assert_eq!(app.panels[0].location.session().unwrap().name, "prod");
        }

        #[test]
        fn ssh_command_without_host_shows_usage_and_local_on_local_is_a_noop() {
            let (_t, mut app, _f) = env();
            submit(&mut app, "ssh");
            assert!(
                app.status.as_deref().unwrap_or("").contains("ssh"),
                "{:?}",
                app.status
            );
            assert!(!app.is_connecting());
            let cwd = app.panels[0].cwd.clone();
            submit(&mut app, "local");
            assert_eq!(app.panels[0].cwd, cwd);
            assert!(!app.has_pending_shell());
        }

        #[test]
        fn enter_and_backspace_navigate_remote_paths() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down); // sub
            press(&mut app, KeyCode::Enter);
            assert!(app.panels[1].loading.is_some(), "loads asynchronously");
            wait_remote(&mut app);
            assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
            assert_eq!(names(&app, 1), vec!["..", "deep.txt"]);
            press(&mut app, KeyCode::Backspace);
            wait_remote(&mut app);
            assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
            assert_eq!(name_at(&app, 1), "sub", "cursor returns to the dir we left");
        }

        #[test]
        fn disconnect_is_marked_and_enter_reconnects() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            f.down.store(true, Ordering::SeqCst);
            f.master_up.store(false, Ordering::SeqCst);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter); // into sub: ssh dies
            wait_remote(&mut app);
            assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"), "stays put");
            assert_eq!(app.panels[1].error.as_deref(), Some(disconnected_msg()));
            assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
            assert!(!app.panels[1].location.session().unwrap().is_alive());
            // network is back, master gone: Enter asks for auth again
            f.down.store(false, Ordering::SeqCst);
            press(&mut app, KeyCode::Enter);
            wait_remote(&mut app);
            assert!(app.has_pending_master());
            run_master_ok(&mut app);
            wait_remote(&mut app);
            assert!(app.panels[1].location.session().unwrap().is_alive());
            assert!(app.panels[1].error.is_none(), "{:?}", app.panels[1].error);
            assert_eq!(names(&app, 1)[1], "sub");
        }

        #[test]
        fn reconnect_with_a_live_master_needs_no_terminal() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            app.panels[1].location.session().unwrap().set_alive(false);
            press(&mut app, KeyCode::Enter);
            wait_remote(&mut app);
            assert!(!app.has_pending_master());
            assert!(app.panels[1].location.session().unwrap().is_alive());
            assert!(f.interactive.lock().unwrap().is_empty());
        }

        // ---- HDIR-38: remote mkdir / rename / delete ----

        fn rename_to(app: &mut App, new: &str) {
            press(app, KeyCode::F(2));
            for _ in 0..40 {
                press(app, KeyCode::Backspace);
            }
            type_str(app, new);
            press(app, KeyCode::Enter);
        }

        #[test]
        fn remote_f7_makes_the_dir_over_ssh_and_is_undoable() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::F(7));
            type_str(&mut app, "new dir");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.status.as_deref(), Some("폴더 생성 중…"));
            assert!(app.task.is_some(), "runs on a worker");
            wait_idle(&mut app);
            wait_remote(&mut app);
            assert_eq!(cmds(&f), vec!["mkdir -- '/srv/data/new dir'".to_string()]);
            assert_eq!(app.status.as_deref(), Some("폴더 생성: new dir"));
            assert_eq!(app.undo.len(), 1);
            ctrl_z(&mut app);
            wait_idle(&mut app);
            wait_remote(&mut app);
            assert_eq!(cmds(&f)[1], "rmdir -- '/srv/data/new dir'");
            assert_eq!(
                app.status.as_deref(),
                Some("되돌림: 폴더 생성 취소 new dir")
            );
        }

        #[test]
        fn remote_f7_with_weird_names_stays_quoted_and_rejects_slashes() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::F(7));
            type_str(&mut app, "한글 'q' -x");
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert_eq!(
                cmds(&f),
                vec!["mkdir -- '/srv/data/한글 '\\''q'\\'' -x'".to_string()]
            );
            press(&mut app, KeyCode::F(7));
            type_str(&mut app, "a/b");
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert_eq!(cmds(&f).len(), 1, "invalid name never reaches ssh");
            assert!(app.status.as_deref().unwrap().starts_with("오류"));
        }

        #[test]
        fn remote_f7_failure_is_reported_without_undo_entry() {
            let (_t, mut app, f) = env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("mkdir"))
                    .map(|_| CmdOutput {
                        code: Some(1),
                        stdout: Vec::new(),
                        stderr: b"mkdir: cannot create directory 'x': File exists\n".to_vec(),
                    })
            });
            connect_prod(&mut app);
            press(&mut app, KeyCode::F(7));
            type_str(&mut app, "x");
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert!(app.status.as_deref().unwrap().contains("File exists"));
            assert_eq!(app.undo.len(), 0);
        }

        #[test]
        fn remote_f2_renames_without_clobbering_and_undo_moves_back() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down); // a.txt
            rename_to(&mut app, "b c.txt");
            assert_eq!(app.status.as_deref(), Some("이름 변경 중…"));
            wait_idle(&mut app);
            wait_remote(&mut app);
            let fwd = crate::remote::rename_cmd(b"/srv/data/a.txt", b"/srv/data/b c.txt");
            assert_eq!(cmds(&f), vec![String::from_utf8(fwd).unwrap()]);
            assert_eq!(app.status.as_deref(), Some("이름 변경: b c.txt"));
            assert_eq!(app.undo.len(), 1);
            ctrl_z(&mut app);
            wait_idle(&mut app);
            let back = crate::remote::rename_cmd(b"/srv/data/b c.txt", b"/srv/data/a.txt");
            assert_eq!(cmds(&f)[1], String::from_utf8(back).unwrap());
            assert_eq!(
                app.status.as_deref(),
                Some("되돌림: 이름 변경 b c.txt → a.txt")
            );
        }

        #[test]
        fn remote_f2_onto_an_existing_name_is_an_error() {
            let (_t, mut app, f) = env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -e"))
                    .map(|_| out(crate::remote::RENAME_EXISTS, ""))
            });
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            rename_to(&mut app, "sub");
            wait_idle(&mut app);
            assert_eq!(app.status.as_deref(), Some("오류: 이미 존재함: sub"));
            assert_eq!(app.undo.len(), 0);
        }

        #[test]
        fn remote_f8_asks_with_a_danger_dialog_naming_the_server() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Char(' ')); // sub
            press(&mut app, KeyCode::Char(' ')); // a.txt
            press(&mut app, KeyCode::F(8));
            let Some((
                Dialog::Confirm {
                    title,
                    message,
                    danger,
                },
                _,
            )) = app.dialog.clone()
            else {
                panic!("expected a confirm dialog: {:?}", app.dialog);
            };
            assert!(danger, "red permanent-delete style");
            assert_eq!(title, "영구 삭제 (원격: prod)");
            assert_eq!(message, vec!["a.txt".to_string(), "sub".to_string()]);
            press(&mut app, KeyCode::Esc);
            assert!(app.dialog.is_none());
            assert!(cmds(&f).is_empty(), "cancel deletes nothing");
        }

        #[test]
        fn remote_f8_confirm_runs_rm_rf_and_is_not_undoable() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Char(' ')); // a.txt
            press(&mut app, KeyCode::Char(' ')); // 한글 b.txt
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.status.as_deref(), Some("영구 삭제 중…"));
            wait_idle(&mut app);
            wait_remote(&mut app);
            let rm: Vec<String> = cmds(&f)
                .into_iter()
                .filter(|c| c.contains("rm -rf --"))
                .collect();
            let want = crate::remote::delete_cmd(
                b"/srv/data",
                &["a.txt".as_bytes(), "한글 b.txt".as_bytes()],
            );
            assert_eq!(rm, vec![String::from_utf8(want).unwrap()]);
            assert_eq!(
                app.status.as_deref(),
                Some("영구 삭제: 2개 (원격 삭제는 되돌릴 수 없음)")
            );
            assert_eq!(app.undo.len(), 0);
            assert!(app.panels[1].selected.is_empty());
            ctrl_z(&mut app);
            assert_eq!(app.status.as_deref(), Some("되돌릴 작업 없음"));
        }

        #[test]
        fn remote_f8_refuses_the_remote_home_directory() {
            let (_t, mut app, f) = env();
            // the delete script itself refuses (it resolves $HOME on the host)
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.contains("rm -rf --"))
                    .map(|_| out(crate::remote::DELETE_PROTECTED, ""))
            });
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down); // sub == $HOME
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert!(app.status.as_deref().unwrap().contains("삭제 거부"));
            assert!(app.status.as_deref().unwrap().contains("홈 디렉터리"));
        }

        #[test]
        fn remote_ops_are_refused_while_another_task_runs() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            let (_tx, rx) = std::sync::mpsc::channel();
            app.task = Some(BgTask {
                rx,
                kind: BgKind::Undo,
            });
            press(&mut app, KeyCode::F(7));
            type_str(&mut app, "nope");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
            assert!(cmds(&f).is_empty());
        }

        #[test]
        fn remote_ops_on_a_dropped_connection_say_so() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            f.down.store(true, Ordering::SeqCst);
            press(&mut app, KeyCode::F(7));
            type_str(&mut app, "x");
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert_eq!(
                app.status.as_deref(),
                Some(&format!("오류: {}", disconnected_msg())[..])
            );
            assert!(!app.panels[1].location.session().unwrap().is_alive());
        }

        // ---- HDIR-39: remote preview and F3 ----

        /// Serve `size\nbody` for preview commands.
        fn serve_files(f: &FakeSsh, body: &'static str) {
            script(f, move |a| {
                let c = crate::testutil::remote_cmd(a)?;
                if c.starts_with("if [ -d ") {
                    return Some(out(0, &format!("{}\n{body}", body.len())));
                }
                None
            });
        }

        fn wait_preview(app: &mut App) {
            let start = Instant::now();
            while app.preview_shown().is_none() {
                assert!(start.elapsed() < Duration::from_secs(5), "preview timeout");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn dev_preview_of_a_remote_file_reads_the_head_over_ssh() {
            let (_t, mut app, f) = env();
            serve_files(&f, "hello 한글\nline2\n");
            app.preview_debounce = Duration::ZERO;
            app.set_mode(Mode::Dev);
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down); // a.txt
            wait_preview(&mut app);
            assert_eq!(
                app.preview_shown(),
                Some(&Preview::Text {
                    lines: vec!["hello 한글".into(), "line2".into()],
                    truncated: false
                })
            );
            let want = crate::remote::preview_cmd(
                &crate::remote::RemoteOs::Linux,
                b"/srv/data/a.txt",
                65536 + 3,
            );
            assert!(cmds(&f).contains(&String::from_utf8(want).unwrap()));
        }

        #[test]
        fn dev_preview_of_a_remote_dir_shows_an_entry_count() {
            let (_t, mut app, f) = env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -d "))
                    .map(|_| out(crate::remote::PREVIEW_DIR, "1\n"))
            });
            app.preview_debounce = Duration::ZERO;
            app.set_mode(Mode::Dev);
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down); // sub (counted remotely)
            wait_preview(&mut app);
            assert_eq!(
                app.preview_shown(),
                Some(&Preview::Info("원격 디렉터리 · 항목 1개".into()))
            );
        }

        #[test]
        fn quick_view_of_a_remote_panel_reads_the_head_over_ssh() {
            let (_t, mut app, f) = env();
            serve_files(&f, "remote quick 한글\n");
            app.preview_debounce = Duration::ZERO;
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down); // a.txt
            let before = cmds(&f).len();
            press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            wait_preview(&mut app);
            assert_eq!(
                app.preview_shown(),
                Some(&Preview::Text {
                    lines: vec!["remote quick 한글".into()],
                    truncated: false
                })
            );
            assert!(cmds(&f).len() > before);
            let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
            assert!(rows.contains("미리보기:a.txt"), "{rows}");
            assert!(rows.contains("remotequick한글"), "{rows}");
            // the remote panel is still the remote listing, one half only
            assert!(app.panels[1].location.is_remote());
            assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data"));
        }

        #[test]
        fn remote_preview_is_not_confused_with_a_local_file_of_the_same_path() {
            let (_t, mut app, f) = env();
            serve_files(&f, "remote text\n");
            app.preview_debounce = Duration::ZERO;
            app.set_mode(Mode::Dev);
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            wait_preview(&mut app);
            assert!(
                matches!(app.preview_shown(), Some(Preview::Text { lines, .. }) if lines[0] == "remote text")
            );
        }

        fn wait_viewer(app: &mut App) {
            let start = Instant::now();
            while matches!(
                app.viewer.as_ref().map(|v| &v.content),
                Some(viewer::Content::Loading)
            ) {
                assert!(start.elapsed() < Duration::from_secs(5), "viewer timeout");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn remote_f3_views_the_head_with_the_4_mib_cap() {
            let (_t, mut app, f) = env();
            serve_files(&f, "first\nsecond\n");
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down); // a.txt
            press(&mut app, KeyCode::F(3));
            assert!(app.viewer.is_some());
            wait_viewer(&mut app);
            let v = app.viewer.as_ref().unwrap();
            assert_eq!(v.path, PathBuf::from("/srv/data/a.txt"));
            assert!(
                matches!(&v.content, viewer::Content::Text { lines, .. } if lines == &["first", "second"])
            );
            let want = crate::remote::preview_cmd(
                &crate::remote::RemoteOs::Linux,
                b"/srv/data/a.txt",
                4 * 1024 * 1024 + 3,
            );
            assert!(cmds(&f).contains(&String::from_utf8(want).unwrap()));
            press(&mut app, KeyCode::Esc);
            assert!(app.viewer.is_none());
        }

        #[test]
        fn remote_f3_on_a_special_file_says_so_and_on_a_dir_does_nothing() {
            let (_t, mut app, f) = env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -d "))
                    .map(|_| out(crate::remote::PREVIEW_SPECIAL, ""))
            });
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down); // sub (dir)
            press(&mut app, KeyCode::F(3));
            assert!(app.viewer.is_none());
            press(&mut app, KeyCode::Down); // a.txt, reported special
            press(&mut app, KeyCode::F(3));
            wait_viewer(&mut app);
            assert!(matches!(&app.viewer.as_ref().unwrap().content,
                viewer::Content::Message(m) if m.contains("특수 파일")));
        }

        #[test]
        fn remote_f3_error_is_shown_in_the_viewer() {
            let (_t, mut app, f) = env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -d "))
                    .map(|_| CmdOutput {
                        code: Some(1),
                        stdout: Vec::new(),
                        stderr: b"wc: x: Permission denied\n".to_vec(),
                    })
            });
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::F(3));
            wait_viewer(&mut app);
            assert!(matches!(&app.viewer.as_ref().unwrap().content,
                viewer::Content::Message(m) if m.contains("Permission denied")));
        }

        // ---- HDIR-40: remote F4 edit and Enter / open-with ----

        type Uploads = Arc<Mutex<Vec<(String, String)>>>;

        /// Fake scp: downloads create `<dest dir>/<basename>` containing
        /// `body`; uploads answer `up` and are recorded with the local file's
        /// content at that moment.
        /// The stamp the fake host reports for any file.
        const REMOTE_STAMP: &str = "7 99 4 1234 4";

        fn scp_hook(f: &FakeSsh, body: &'static str, up: CmdOutput) -> Uploads {
            let uploads: Uploads = Arc::new(Mutex::new(Vec::new()));
            let rec = Arc::clone(&uploads);
            script(f, move |a| {
                if a[0] != "scp" {
                    // the upload's resolve and mktemp scripts (see remote_ops)
                    let c = crate::testutil::remote_cmd(a)?;
                    let unq = |q: &str| q[1..q.len() - 1].replace("'\\''", "'");
                    if c.starts_with("f=") {
                        return Some(out(0, REMOTE_STAMP));
                    }
                    if let Some(r) = c.strip_prefix("p=") {
                        let q = r.split_once("; n=0\n").unwrap().0;
                        return Some(out(0, &format!("{}\0", unq(q))));
                    }
                    if let Some(r) = c.split_once("t=$(mktemp ").map(|(_, r)| r) {
                        let q = r.split_once(") || exit 1").unwrap().0;
                        return Some(out(0, &format!("{}\0", unq(q).replace("XXXXXX", "Ab12Cd"))));
                    }
                    return None;
                }
                let (src, dst) = (&a[a.len() - 2], &a[a.len() - 1]);
                if dst.starts_with("prod-web:") {
                    let content = fs::read_to_string(src).unwrap_or_default();
                    rec.lock().unwrap().push((dst.clone(), content));
                    return Some(up.clone());
                }
                let name = src.rsplit('/').next().unwrap();
                fs::write(Path::new(dst).join(name), body).unwrap();
                Some(out(0, ""))
            });
            uploads
        }

        /// Editor fake: remembers (path, content before, dir mode), then
        /// writes `after` (nothing when `None`).
        fn edit_with(app: &mut App, after: Option<&'static str>) -> Arc<Mutex<Vec<String>>> {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let s2 = Arc::clone(&seen);
            app.editor_runner = Arc::new(move |argv: &[OsString]| {
                use std::os::unix::fs::PermissionsExt;
                let p = PathBuf::from(argv.last().unwrap());
                let mode = p.parent().unwrap().metadata().unwrap().permissions().mode() & 0o777;
                s2.lock().unwrap().push(format!(
                    "{}|{}|{:o}",
                    p.display(),
                    fs::read_to_string(&p).unwrap(),
                    mode
                ));
                if let Some(a) = after {
                    fs::write(&p, a).unwrap();
                }
                Ok(())
            });
            seen
        }

        fn wait_uploads(app: &mut App) {
            let start = Instant::now();
            while app.has_uploads() {
                assert!(start.elapsed() < Duration::from_secs(5), "upload timeout");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        /// Connected, cursor on a.txt, editor "ed".
        fn edit_env() -> (TempDir, App, Arc<FakeSsh>) {
            let (t, mut app, f) = env();
            app.editor_vars = (None, Some("ed".into()));
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            (t, app, f)
        }

        fn f4_and_download(app: &mut App) {
            press(app, KeyCode::F(4));
            assert_eq!(app.status.as_deref(), Some("내려받는 중…"));
            wait_idle(app);
        }

        #[test]
        fn remote_f4_downloads_edits_and_uploads_a_changed_file() {
            let (_t, mut app, f) = edit_env();
            let ups = scp_hook(&f, "orig", out(0, ""));
            let seen = edit_with(&mut app, Some("edited"));
            f4_and_download(&mut app);
            assert!(app.has_pending_edit());
            app.run_edit(|f| Ok(f()));
            let seen = seen.lock().unwrap().clone();
            assert_eq!(seen.len(), 1);
            let (path, rest) = seen[0].split_once('|').unwrap();
            assert!(
                path.ends_with("/a.txt") && !path.starts_with("/srv"),
                "{path}"
            );
            assert_eq!(rest, "orig|700", "private dir, downloaded content");
            assert_eq!(
                app.status.as_deref(),
                Some("변경 확인 중…: a.txt"),
                "hashing runs on a worker"
            );
            wait_uploads(&mut app);
            let ups = ups.lock().unwrap().clone();
            assert_eq!(ups.len(), 1);
            assert_eq!(ups[0].0, "prod-web:/srv/data/.hdir-edit.Ab12Cd");
            assert_eq!(ups[0].1, "edited");
            let tmp = ups[0].0.strip_prefix("prod-web:").unwrap();
            let want = crate::remote::replace_cmd(
                &crate::remote::RemoteOs::Linux,
                tmp.as_bytes(),
                b"/srv/data/a.txt",
                6,
                REMOTE_STAMP.as_bytes(),
            );
            assert!(cmds(&f).contains(&String::from_utf8(want).unwrap()));
            assert_eq!(app.status.as_deref(), Some("편집 완료: a.txt (업로드됨)"));
            assert!(!Path::new(path).exists(), "temp copy removed after upload");
        }

        #[test]
        fn remote_f4_without_changes_uploads_nothing_and_cleans_up() {
            for after in [None, Some("orig")] {
                let (_t, mut app, f) = edit_env();
                let ups = scp_hook(&f, "orig", out(0, ""));
                let seen = edit_with(&mut app, after);
                f4_and_download(&mut app);
                app.run_edit(|f| Ok(f()));
                wait_uploads(&mut app);
                assert!(ups.lock().unwrap().is_empty());
                assert_eq!(app.status.as_deref(), Some("편집 완료: a.txt (변경 없음)"));
                let path = seen.lock().unwrap()[0]
                    .split('|')
                    .next()
                    .unwrap()
                    .to_string();
                assert!(!Path::new(&path).exists());
            }
        }

        #[test]
        fn remote_f4_upload_failure_keeps_the_temp_copy_and_names_it() {
            let (_t, mut app, f) = edit_env();
            let ups = scp_hook(
                &f,
                "orig",
                CmdOutput {
                    code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"scp: write failed: No space left on device\n".to_vec(),
                },
            );
            let seen = edit_with(&mut app, Some("precious edits"));
            f4_and_download(&mut app);
            app.run_edit(|f| Ok(f()));
            wait_uploads(&mut app);
            let path = seen.lock().unwrap()[0]
                .split('|')
                .next()
                .unwrap()
                .to_string();
            let status = app.status.clone().unwrap();
            assert!(status.starts_with("업로드 실패: a.txt"), "{status}");
            assert!(status.contains("No space left"), "{status}");
            assert!(status.contains(&path), "tells where the copy is: {status}");
            assert_eq!(fs::read_to_string(&path).unwrap(), "precious edits");
            let tmp = ups.lock().unwrap()[0]
                .0
                .strip_prefix("prod-web:")
                .unwrap()
                .to_string();
            let rm = String::from_utf8(crate::remote::rm_file_cmd(tmp.as_bytes())).unwrap();
            assert!(cmds(&f).contains(&rm), "remote temp file cleaned up");
            fs::remove_dir_all(Path::new(&path).parent().unwrap()).unwrap();
        }

        #[test]
        fn remote_f4_download_failure_is_an_error_and_starts_no_editor() {
            let (_t, mut app, f) = edit_env();
            script(&f, |a| {
                if crate::testutil::remote_cmd(a).is_some_and(|c| c.starts_with("f=")) {
                    return Some(out(0, REMOTE_STAMP));
                }
                (a[0] == "scp").then(|| CmdOutput {
                    code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"scp: /srv/data/a.txt: Permission denied\n".to_vec(),
                })
            });
            press(&mut app, KeyCode::F(4));
            wait_idle(&mut app);
            assert!(!app.has_pending_edit());
            assert!(app.status.as_deref().unwrap().contains("Permission denied"));
        }

        #[test]
        fn remote_f4_uploads_even_when_the_editor_exits_with_an_error() {
            let (_t, mut app, f) = edit_env();
            let ups = scp_hook(&f, "orig", out(0, ""));
            app.editor_runner = Arc::new(|argv: &[OsString]| {
                fs::write(argv.last().unwrap(), "saved before crash").unwrap();
                Err("편집기가 오류로 종료됨 (종료 코드 1)".into())
            });
            f4_and_download(&mut app);
            app.run_edit(|f| Ok(f()));
            wait_uploads(&mut app);
            assert_eq!(ups.lock().unwrap()[0].1, "saved before crash");
        }

        #[test]
        fn remote_f4_from_the_remote_viewer_edits_that_file() {
            let (_t, mut app, f) = edit_env();
            serve_files(&f, "view me");
            let ups = scp_hook(&f, "orig", out(0, ""));
            let hook_inner = f.hook.lock().unwrap().take().unwrap();
            // previews answer first, scp falls through to the scp hook
            let preview_answer = |a: &[String]| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -d "))
                    .map(|_| out(0, "7\nview me"))
            };
            script(&f, move |a| preview_answer(a).or_else(|| hook_inner(a)));
            edit_with(&mut app, Some("edited in viewer"));
            press(&mut app, KeyCode::F(3));
            wait_viewer(&mut app);
            press(&mut app, KeyCode::F(4));
            assert_eq!(app.status.as_deref(), Some("내려받는 중…"));
            wait_idle(&mut app);
            assert!(app.has_pending_edit());
            app.run_edit(|f| Ok(f()));
            wait_uploads(&mut app);
            assert_eq!(ups.lock().unwrap()[0].1, "edited in viewer");
            assert!(app.viewer.is_some(), "viewer stays open and reloads");
        }

        #[test]
        fn remote_f4_uploads_when_the_content_changed_but_size_and_mtime_were_restored() {
            let (_t, mut app, f) = edit_env();
            let ups = scp_hook(&f, "orig", out(0, ""));
            app.editor_runner = Arc::new(|argv: &[OsString]| {
                let p = PathBuf::from(argv.last().unwrap());
                let old = fs::metadata(&p).unwrap().modified().unwrap();
                fs::write(&p, "ORIG").unwrap(); // same length
                fs::File::options()
                    .write(true)
                    .open(&p)
                    .unwrap()
                    .set_modified(old)
                    .unwrap();
                Ok(())
            });
            f4_and_download(&mut app);
            app.run_edit(|f| Ok(f()));
            wait_uploads(&mut app);
            assert_eq!(ups.lock().unwrap().len(), 1, "content decides");
            assert_eq!(ups.lock().unwrap()[0].1, "ORIG");
        }

        #[test]
        fn remote_f4_unchanged_after_an_editor_error_keeps_the_editor_message() {
            let (_t, mut app, f) = edit_env();
            let ups = scp_hook(&f, "orig", out(0, ""));
            app.editor_runner =
                Arc::new(|_: &[OsString]| Err("편집기가 오류로 종료됨 (종료 코드 1)".into()));
            f4_and_download(&mut app);
            app.run_edit(|f| Ok(f()));
            wait_uploads(&mut app);
            assert!(ups.lock().unwrap().is_empty());
            assert_eq!(
                app.status.as_deref(),
                Some("편집기가 오류로 종료됨 (종료 코드 1)")
            );
        }

        /// F4 edit of a.txt with `up` as the uploader (scp only serves the
        /// download), left running after `run_edit`.
        fn editing_with_uploader(
            up: impl Fn(&RemoteSession, &Path, &Path, &[u8]) -> Result<(), String>
            + Send
            + Sync
            + 'static,
        ) -> (TempDir, App, Arc<FakeSsh>) {
            let (t, mut app, f) = edit_env();
            scp_hook(&f, "orig", out(0, ""));
            app.uploader = Arc::new(up);
            edit_with(&mut app, Some("slow edit"));
            f4_and_download(&mut app);
            app.run_edit(|f| Ok(f()));
            assert!(app.has_uploads());
            (t, app, f)
        }

        #[test]
        fn quitting_waits_for_a_running_upload() {
            let (_t, mut app, _f) = editing_with_uploader(|_, _, _, _| {
                std::thread::sleep(Duration::from_millis(60));
                Ok(())
            });
            let mut err = Vec::new();
            assert!(app.quit_uploads(Duration::from_secs(5), &mut err));
            assert!(err.is_empty(), "{}", String::from_utf8_lossy(&err));
            assert!(!app.has_uploads());
        }

        #[test]
        fn quit_timeout_keeps_the_edited_copy_and_reports_where_it_goes() {
            let (_t, mut app, _f) = editing_with_uploader(|_, local, _, _| {
                std::thread::sleep(Duration::from_millis(400));
                assert_eq!(fs::read_to_string(local).unwrap(), "slow edit");
                Ok(())
            });
            let mut err = Vec::new();
            assert!(
                !app.quit_uploads(Duration::from_millis(30), &mut err),
                "an unfinished upload fails the exit code"
            );
            let text = String::from_utf8(err).unwrap();
            assert!(
                text.starts_with("hdir: 업로드가 끝나지 않음: a.txt"),
                "{text}"
            );
            assert!(
                text.contains("원격 대상: prod-web:/srv/data/a.txt"),
                "{text}"
            );
            let local = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("편집한 복사본: "))
                .expect("names the local copy");
            // the worker finishing later must not delete what was reported
            std::thread::sleep(Duration::from_millis(600));
            assert_eq!(fs::read_to_string(local).unwrap(), "slow edit");
            fs::remove_dir_all(Path::new(local).parent().unwrap()).unwrap();
        }

        #[test]
        fn quit_reports_failed_uploads_with_their_kept_copies() {
            let (_t, mut app, _f) =
                editing_with_uploader(|_, _, _, _| Err("scp: No space left on device".into()));
            let start = Instant::now();
            while app.has_uploads() {
                assert!(start.elapsed() < Duration::from_secs(5));
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(app.status.as_deref().unwrap().starts_with("업로드 실패"));
            let mut err = Vec::new();
            assert!(!app.quit_uploads(Duration::from_secs(1), &mut err));
            let text = String::from_utf8(err).unwrap();
            assert!(text.contains("No space left"), "{text}");
            assert!(
                text.contains("원격 대상: prod-web:/srv/data/a.txt"),
                "{text}"
            );
            let local = text
                .lines()
                .find_map(|l| l.trim().strip_prefix("편집한 복사본: "))
                .unwrap();
            assert_eq!(fs::read_to_string(local).unwrap(), "slow edit");
            // reported once
            let mut again = Vec::new();
            assert!(app.quit_uploads(Duration::from_millis(10), &mut again));
            assert!(again.is_empty());
            fs::remove_dir_all(Path::new(local).parent().unwrap()).unwrap();
        }

        #[test]
        fn remote_f4_is_refused_while_busy_and_on_directories() {
            let (_t, mut app, f) = edit_env();
            let (_tx, rx) = std::sync::mpsc::channel();
            app.task = Some(BgTask {
                rx,
                kind: BgKind::Undo,
            });
            press(&mut app, KeyCode::F(4));
            assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
            app.task = None;
            app.status = None;
            press(&mut app, KeyCode::Up); // sub (dir)
            press(&mut app, KeyCode::F(4));
            assert!(app.task.is_none() && app.status.is_none());
            assert!(f.calls.lock().unwrap().iter().all(|a| a[0] != "scp"));
        }

        /// Launcher fake logging `kind argv @cwd`.
        struct LaunchLog(Arc<Mutex<Vec<String>>>);

        impl crate::launcher::Launcher for LaunchLog {
            fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("run {} @{}", join(argv), cwd.display()));
                Ok(())
            }
            fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("spawn {} @{}", join(argv), cwd.display()));
                Ok(())
            }
            fn wait_key(&self) {}
        }

        fn join(argv: &[OsString]) -> String {
            argv.iter()
                .map(|a| a.to_string_lossy())
                .collect::<Vec<_>>()
                .join("|")
        }

        fn launch_log(app: &mut App) -> Arc<Mutex<Vec<String>>> {
            let log = Arc::new(Mutex::new(Vec::new()));
            app.launcher = Arc::new(LaunchLog(Arc::clone(&log)));
            log
        }

        fn wait_log(log: &Arc<Mutex<Vec<String>>>, app: &mut App) -> Vec<String> {
            let start = Instant::now();
            while log.lock().unwrap().is_empty() {
                assert!(start.elapsed() < Duration::from_secs(5), "launch timeout");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            log.lock().unwrap().clone()
        }

        fn txt_rule(wait: bool) -> crate::assoc::AssocTable {
            crate::assoc::AssocTable::from_rules(vec![AssocRule {
                ext: Some(vec!["txt".into()]),
                glob: None,
                cmd: "cat {}".into(),
                wait,
                background: false,
                name: None,
            }])
            .0
        }

        #[test]
        fn remote_enter_runs_a_rule_on_a_downloaded_copy_and_removes_it_after() {
            let (_t, mut app, f) = edit_env();
            let ups = scp_hook(&f, "orig", out(0, ""));
            let log = launch_log(&mut app);
            app.settings.assoc = txt_rule(true);
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert!(app.has_pending_run(), "queued for the main loop");
            app.run_pending(|f| Ok(f()));
            let got = log.lock().unwrap().clone();
            assert_eq!(got.len(), 1, "{got:?}");
            let line = &got[0];
            assert!(
                line.starts_with("run ") && line.contains("|-c|cat \"$1\"|hdir|"),
                "{line}"
            );
            let local = line.split('|').nth(4).unwrap().to_string();
            assert!(
                local.ends_with("/a.txt") && !local.starts_with("/srv"),
                "{local}"
            );
            assert!(line.contains(&format!(
                "@{}",
                Path::new(&local).parent().unwrap().display()
            )));
            assert!(
                !Path::new(&local).exists(),
                "temp copy removed after the run"
            );
            assert!(
                ups.lock().unwrap().is_empty(),
                "read-only use: never uploaded"
            );
            assert_eq!(app.status.as_deref(), Some("실행 완료: a.txt"));
        }

        #[test]
        fn remote_enter_on_text_without_a_rule_opens_the_remote_viewer() {
            let (_t, mut app, f) = edit_env();
            serve_files(&f, "just text\n");
            press(&mut app, KeyCode::Enter);
            let start = Instant::now();
            while app.viewer.is_none() {
                assert!(start.elapsed() < Duration::from_secs(5), "no viewer");
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            wait_viewer(&mut app);
            assert!(matches!(&app.viewer.as_ref().unwrap().content,
                viewer::Content::Text { lines, .. } if lines == &["just text"]));
            assert!(
                f.calls.lock().unwrap().iter().all(|a| a[0] != "scp"),
                "no download"
            );
        }

        #[test]
        fn remote_enter_on_a_binary_file_opens_a_downloaded_copy_with_the_system_opener() {
            let (_t, mut app, f) = edit_env();
            let preview_bin = |a: &[String]| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -d "))
                    .map(|_| out(0, "4\n\0\0\0\0"))
            };
            let _ups = scp_hook(&f, "\0\0\0\0", out(0, ""));
            let scp_inner = f.hook.lock().unwrap().take().unwrap();
            script(&f, move |a| preview_bin(a).or_else(|| scp_inner(a)));
            let log = launch_log(&mut app);
            press(&mut app, KeyCode::Enter);
            let got = wait_log(&log, &mut app);
            assert!(
                got[0].starts_with(&format!("spawn {}|", assoc::system_opener())),
                "{got:?}"
            );
            let local = got[0]
                .split('|')
                .nth(1)
                .unwrap()
                .split(" @")
                .next()
                .unwrap();
            assert!(
                local.ends_with("/a.txt") && !local.starts_with("/srv"),
                "{local}"
            );
            assert!(
                Path::new(local).exists(),
                "a background opener may still be reading it"
            );
        }

        #[test]
        fn remote_enter_on_a_special_file_reports_it() {
            let (_t, mut app, f) = edit_env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -d "))
                    .map(|_| out(crate::remote::PREVIEW_SPECIAL, ""))
            });
            press(&mut app, KeyCode::Enter);
            let start = Instant::now();
            while app.status.as_deref() != Some("특수 파일은 열 수 없음") {
                assert!(start.elapsed() < Duration::from_secs(5), "{:?}", app.status);
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn remote_open_with_menu_offers_rules_system_and_viewer() {
            let (_t, mut app, f) = edit_env();
            serve_files(&f, "menu text\n");
            let hook_inner = {
                let _ups = scp_hook(&f, "orig", out(0, ""));
                f.hook.lock().unwrap().take().unwrap()
            };
            let preview_answer = |a: &[String]| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.starts_with("if [ -d "))
                    .map(|_| out(0, "10\nmenu text\n"))
            };
            script(&f, move |a| preview_answer(a).or_else(|| hook_inner(a)));
            let log = launch_log(&mut app);
            app.settings.assoc = txt_rule(false);
            press_mods(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
            let items = app.menu.as_ref().expect("menu").menu.items.clone();
            assert_eq!(items.last().unwrap(), "뷰어(F3)");
            assert!(items.len() >= 3, "{items:?}");
            // "cat {}" rule, foreground: downloaded copy, run suspended
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert!(app.has_pending_run());
            app.run_pending(|f| Ok(f()));
            assert!(log.lock().unwrap()[0].contains("cat \"$1\""));
            // viewer entry reads over ssh
            press_mods(&mut app, KeyCode::Enter, KeyModifiers::SHIFT);
            for _ in 1..items.len() {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            wait_viewer(&mut app);
            assert!(app.viewer.is_some());
        }

        // ---- HDIR-41: remote command line ----

        /// Launcher fake for command line runs: logs argv/cwd and the prompt.
        struct ShellLog {
            log: Arc<Mutex<Vec<String>>>,
            code: i32,
        }

        impl crate::launcher::Launcher for ShellLog {
            fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                unreachable!("command lines use run_shell")
            }
            fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                Ok(())
            }
            fn wait_key(&self) {}
            fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("shell {} @{}", join(argv), cwd.display()));
                Ok(self.code)
            }
            fn wait_key_after(&self, code: i32) {
                self.log.lock().unwrap().push(format!("prompt {code}"));
            }
        }

        fn shell_log(app: &mut App, code: i32) -> Arc<Mutex<Vec<String>>> {
            let log = Arc::new(Mutex::new(Vec::new()));
            app.launcher = Arc::new(ShellLog {
                log: Arc::clone(&log),
                code,
            });
            log
        }

        fn listings(f: &FakeSsh) -> usize {
            f.calls
                .lock()
                .unwrap()
                .iter()
                .filter_map(|a| crate::testutil::remote_cmd(a))
                .filter(|c| c.contains("find "))
                .count()
        }

        #[test]
        fn remote_command_runs_over_ssh_t_in_the_remote_cwd_then_prompts_and_reloads() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            let log = shell_log(&mut app, 7);
            let before = listings(&f);
            submit(&mut app, "ls -la \"it's\"");
            assert!(app.has_pending_shell(), "queued for the main loop");
            assert!(log.lock().unwrap().is_empty());
            app.run_shell(|f| Ok(f()));
            let t = app.panels[1].location.session().unwrap().target.clone();
            let want = crate::remote::remote_shell_argv(&t, b"/srv/data", "ls -la \"it's\"");
            let got = log.lock().unwrap().clone();
            assert_eq!(
                got,
                vec![format!("shell {} @.", join(&want)), "prompt 7".to_string()]
            );
            assert!(got[0].contains("|-t|--|prod-web|cd -- '/srv/data' && {\nls -la \"it's\"\n}"));
            assert_eq!(app.status.as_deref(), Some("종료 코드 7: ls -la \"it's\""));
            wait_remote(&mut app);
            assert!(listings(&f) > before, "remote panels are reloaded");
            assert!(!app.has_pending_shell());
        }

        #[test]
        fn remote_cd_is_resolved_on_the_server_without_leaving_the_tui() {
            let (_t, mut app, f) = env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.contains("&& cd -- "))
                    .map(|c| {
                        if c.contains("'nope'") {
                            CmdOutput {
                                code: Some(1),
                                stdout: Vec::new(),
                                stderr: b"sh: cd: nope: No such file or directory\n".to_vec(),
                            }
                        } else {
                            out(0, "/srv/data/sub\0")
                        }
                    })
            });
            connect_prod(&mut app);
            submit(&mut app, "cd sub");
            assert!(!app.has_pending_shell(), "cd never suspends");
            wait_idle(&mut app);
            wait_remote(&mut app);
            assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
            assert_eq!(names(&app, 1), vec!["..", "deep.txt"]);
            assert!(all_cmds(&f).contains(
                &"cd -- '/srv/data' && cd -- 'sub' && printf '%s\\0' \"$PWD\"".to_string()
            ));
            // cd - returns, cd to a missing dir reports the server's reason
            submit(&mut app, "cd -");
            wait_idle(&mut app);
            wait_remote(&mut app);
            assert_eq!(
                app.panels[1].cwd,
                PathBuf::from("/srv/data/sub"),
                "scripted pwd"
            );
            submit(&mut app, "cd nope");
            wait_idle(&mut app);
            assert!(app.status.as_deref().unwrap().contains("No such file"));
            assert_eq!(app.panels[1].cwd, PathBuf::from("/srv/data/sub"));
        }

        #[test]
        fn remote_cd_variants_build_the_right_targets() {
            let (_t, mut app, f) = env();
            script(&f, |a| {
                crate::testutil::remote_cmd(a)
                    .filter(|c| c.contains("&& cd -- "))
                    .map(|_| out(0, "/srv/data\0"))
            });
            connect_prod(&mut app);
            for line in ["cd", "cd ~", "cd ~/ab", "cd '/x y'", "cd .."] {
                submit(&mut app, line);
                wait_idle(&mut app);
                wait_remote(&mut app);
            }
            let cds: Vec<String> = all_cmds(&f)
                .into_iter()
                .filter(|c| c.contains("&& cd -- "))
                .collect();
            let tail = " && printf '%s\\0' \"$PWD\"";
            let pre = "cd -- '/srv/data' && cd -- ";
            assert_eq!(
                cds,
                vec![
                    format!("{pre}\"$HOME\"{tail}"),
                    format!("{pre}\"$HOME\"{tail}"),
                    format!("{pre}\"$HOME\"'/ab'{tail}"),
                    format!("{pre}'/x y'{tail}"),
                    format!("{pre}'..'{tail}"),
                ]
            );
        }

        #[test]
        fn complex_cd_lines_go_to_the_remote_shell() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            submit(&mut app, "cd sub && ls");
            assert!(app.has_pending_shell());
        }

        #[test]
        fn remote_command_on_a_dead_connection_does_not_start() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            app.panels[1].location.session().unwrap().set_alive(false);
            submit(&mut app, "ls");
            assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
            assert!(!app.has_pending_shell());
            submit(&mut app, "cd sub");
            assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
        }

        #[test]
        fn local_panels_still_run_commands_locally_with_the_shell() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::Tab);
            submit(&mut app, "echo hi");
            assert!(app.has_pending_shell());
            let log = shell_log(&mut app, 0);
            app.run_shell(|f| Ok(f()));
            let got = log.lock().unwrap().clone();
            assert!(got[0].contains("|-c|echo hi @"), "{got:?}");
            assert!(!got[0].starts_with("shell ssh"), "{got:?}");
        }

        /// Answers for transfers: remote kind checks say "missing" unless
        /// the path is in `there` (then a file), staging dirs are made, the
        /// scan reports one small item without links, and a download writes
        /// `new` into the local target dir.
        fn remote_has(f: &FakeSsh, there: &'static [&'static str]) {
            remote_has_as(f, there, transfer::IS_OTHER);
        }

        /// `there` exist on the server as the kind `code` says.
        fn remote_has_as(f: &FakeSsh, there: &'static [&'static str], code: i32) {
            script(f, move |a| {
                if a[0] == "pipe" {
                    let (src, dst) = crate::testutil::pipe_ends(a);
                    if !dst.starts_with("prod-web:") {
                        let name = Path::new(&src).file_name().unwrap().to_owned();
                        fs::write(Path::new(&dst).join(name), "new").unwrap();
                    }
                    return Some(out(0, ""));
                }
                let c = crate::testutil::remote_cmd(a)?;
                if c.ends_with("|| exit 46") {
                    return Some(out(0, "")); // rename into place
                }
                if c.contains("| cksum") {
                    return Some(out(0, "1 2\n"));
                }
                if c.contains("ls -dn --") {
                    return Some(out(0, "0\n")); // no ACLs
                }
                if c.contains("then python3 -c '") {
                    return Some(out(0, "0\n")); // no user.* xattrs
                }
                if c.contains("for f do printf .") {
                    return Some(out(0, "1\n")); // the entry count
                }
                if let Some(rest) = c.strip_prefix("if [ -L '") {
                    let path = rest.split_once('\'').unwrap().0;
                    let hit = there.contains(&path);
                    return Some(out(if hit { code } else { transfer::NOT_THERE }, ""));
                }
                if let Some(o) = crate::testutil::fake_mktemp(c) {
                    return Some(o);
                }
                if let Some(o) = crate::testutil::fake_quarantine(c) {
                    return Some(o);
                }
                if c.ends_with("&& stat -c %d:%i -- .") {
                    return Some(out(0, "5:6\n"));
                }
                if c.contains(" || exit 1; c=$(pwd -P && echo x)") {
                    return Some(out(0, "9:9\n9:1\n")); // destination parents
                }
                if c.contains(" || exit 1; f='") {
                    return Some(out(0, "0")); // link re-check: none
                }
                if c.contains("; do k=$(du -sk") {
                    return Some(out(0, "0\x00"));
                }
                None
            });
        }

        fn scps(f: &FakeSsh) -> Vec<(String, String)> {
            f.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a[0] == "pipe")
                .map(|a| crate::testutil::pipe_ends(a))
                .collect()
        }

        /// Cursor on `name` in the active panel.
        fn cursor_to(app: &mut App, name: &str) {
            for _ in 0..20 {
                if name_at(app, app.active) == name {
                    return;
                }
                press(app, KeyCode::Down);
            }
            panic!("{name} not found");
        }

        #[test]
        fn f5_on_a_remote_panel_downloads_into_the_local_panel() {
            let (_t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            cursor_to(&mut app, "a.txt");
            press(&mut app, KeyCode::F(5));
            match app.dialog.as_ref().expect("target dialog") {
                (Dialog::Input { value, .. }, _) => {
                    assert_eq!(*value, app.panels[0].cwd.to_string_lossy())
                }
                _ => panic!("not an input dialog"),
            }
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            assert_eq!(app.status.as_deref(), Some("복사 완료: 1개"));
            let sent = scps(&f);
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].0, "prod-web:/srv/data/a.txt");
            let stage = Path::new(&sent[0].1);
            assert_eq!(stage.parent(), Some(app.panels[0].cwd.as_path()));
            assert!(
                stage
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".hdir-xfer.")
            );
            assert_eq!(fs::read(app.panels[0].cwd.join("a.txt")).unwrap(), b"new");
            assert!(!stage.exists(), "the stage is gone");
        }

        #[test]
        fn f5_on_the_local_panel_uploads_into_the_remote_cwd() {
            let (_t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            assert_eq!(app.status.as_deref(), Some("복사 완료: 1개"));
            assert_eq!(
                scps(&f),
                vec![(
                    app.panels[0]
                        .cwd
                        .join("f.txt")
                        .to_string_lossy()
                        .into_owned(),
                    "prod-web:/srv/data/.hdir-xfer.ABC123".to_string()
                )]
            );
        }

        fn queue_upload_of_f_txt_behind_a_held_slot(
            app: &mut App,
        ) -> std::sync::mpsc::Sender<BgResult> {
            press(app, KeyCode::Tab);
            cursor_to(app, "f.txt");
            let (tx, rx) = std::sync::mpsc::channel();
            app.task = Some(BgTask {
                rx,
                kind: BgKind::Undo,
            });
            press(app, KeyCode::F(5));
            press(app, KeyCode::Enter);
            assert_eq!(app.queue.waiting(), 1, "{:?}", app.status);
            tx
        }

        fn a_failed_copy_from_prod(app: &mut App) {
            let id = app
                .queue
                .enqueue(
                    crate::tasks::Meta {
                        kind: crate::tasks::Kind::Copy,
                        from: "a.txt".into(),
                        to: "/tmp".into(),
                        paths: vec![PathBuf::from("/srv/data/a.txt")],
                        host: Some("prod".into()),
                        ..Default::default()
                    },
                    Queued {
                        what: What::Batches(Vec::new()),
                        kind: JobKind::Copy,
                        src_panel: 0,
                        src_at: (None, PathBuf::new()),
                    },
                )
                .id;
            app.queue.next_start();
            app.queue.finish(
                id,
                crate::tasks::State::Failed,
                Some("download failed".into()),
            );
        }

        #[test]
        fn a_permanent_remote_delete_asks_again_after_a_failed_download_of_it() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            a_failed_copy_from_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down); // a.txt
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            match &app.dialog.as_ref().expect("asks again").0 {
                Dialog::Choice {
                    message, selected, ..
                } => {
                    assert!(message.iter().any(|m| m.contains("#1")), "{message:?}");
                    assert_eq!(*selected, 0, "Cancel by default");
                }
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Enter);
            assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
            assert!(app.task.is_none());
        }

        #[test]
        fn a_download_that_fails_while_the_delete_dialog_is_open_is_noticed_at_enter() {
            let (_t, mut app, f) = env();
            connect_prod(&mut app);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::F(8));
            assert!(app.dialog.is_some());
            a_failed_copy_from_prod(&mut app); // fails while the dialog is open
            press(&mut app, KeyCode::Enter);
            assert!(
                matches!(app.dialog, Some((Dialog::Choice { .. }, _))),
                "{:?}",
                app.dialog
            );
            assert!(cmds(&f).iter().all(|c| !c.contains("rm -rf")));
        }

        #[test]
        fn a_problem_on_another_host_or_this_computer_does_not_stop_a_remote_delete() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            let id = app
                .queue
                .enqueue(
                    crate::tasks::Meta {
                        kind: crate::tasks::Kind::Copy,
                        paths: vec![PathBuf::from("/srv/data/a.txt")],
                        host: None, // this computer, same spelling
                        ..Default::default()
                    },
                    Queued {
                        what: What::Batches(Vec::new()),
                        kind: JobKind::Copy,
                        src_panel: 0,
                        src_at: (None, PathBuf::new()),
                    },
                )
                .id;
            app.queue.next_start();
            app.queue.finish(id, crate::tasks::State::Failed, None);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.status.as_deref(), Some("영구 삭제 중…"));
            wait_idle(&mut app);
        }

        #[test]
        fn an_upload_skipped_without_asking_holds_the_delete_of_the_folder() {
            let (t, mut app, f) = env();
            remote_has_as(&f, &["/srv/data/adir"], transfer::IS_DIR);
            connect_prod(&mut app);
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "adir");
            let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
            app.task = Some(BgTask {
                rx,
                kind: BgKind::Undo,
            });
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter); // job 1: upload adir, waits
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter); // job 2: delete adir, waits
            assert_eq!(app.queue.waiting(), 2, "{:?}", app.status);
            drop(tx);
            wait_idle(&mut app);
            assert_eq!(
                app.queue.get(1).unwrap().state,
                crate::tasks::State::Partial,
                "skipped, not done"
            );
            assert_eq!(
                app.queue.get(2).unwrap().state,
                crate::tasks::State::Cancelled,
                "{:?}",
                app.queue.get(2).unwrap().note
            );
            assert!(t.path().join("adir/inner.txt").exists(), "never deleted");
        }

        #[test]
        fn a_waiting_upload_fails_when_its_server_drops_and_never_runs_elsewhere() {
            let (_t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
            // the connection drops while the job waits
            let session = app.panels[1].location.session().unwrap().clone();
            session.set_alive(false);
            app.tick();
            assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Failed);
            let note = app.queue.get(1).unwrap().note.clone().unwrap();
            assert!(note.contains("서버 연결이 끊겨"), "{note}");
            assert_eq!(app.queue.waiting(), 0);
            // even when the connection is back (the same session revived),
            // the failed job does not run
            session.set_alive(true);
            drop(tx);
            wait_idle(&mut app);
            assert!(scps(&f).is_empty(), "{:?}", scps(&f));
        }

        #[test]
        fn a_delete_waiting_behind_a_dropped_upload_of_the_same_file_is_held() {
            let (_t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
            // delete the same file (the cursor is on it): waits too
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.queue.waiting(), 2);
            app.panels[1].location.session().unwrap().set_alive(false);
            app.tick();
            assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Failed);
            assert_eq!(
                app.queue.get(2).unwrap().state,
                crate::tasks::State::Cancelled
            );
            drop(tx);
            wait_idle(&mut app);
            assert!(app.panels[0].cwd.join("f.txt").exists(), "never deleted");
        }

        #[test]
        fn a_waiting_upload_still_goes_to_its_own_host_after_the_panel_moved_on() {
            let (_t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
            // the right panel leaves the server for a local folder
            let local = app.panels[0].cwd.clone();
            app.go_local_dir(1, local);
            wait_remote(&mut app);
            assert!(!app.panels[1].location.is_remote());
            drop(tx);
            wait_idle(&mut app);
            let sent = scps(&f);
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(sent[0].1.starts_with("prod-web:/srv/data/"), "{sent:?}");
        }

        #[test]
        fn a_local_source_that_changed_while_the_upload_waited_is_not_sent() {
            let (_t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            let tx = queue_upload_of_f_txt_behind_a_held_slot(&mut app);
            let f_txt = app.panels[0].cwd.join("f.txt");
            fs::remove_file(&f_txt).unwrap();
            fs::create_dir(&f_txt).unwrap();
            drop(tx);
            wait_idle(&mut app);
            assert!(scps(&f).is_empty(), "{:?}", scps(&f));
            assert_eq!(app.queue.get(1).unwrap().state, crate::tasks::State::Failed);
            assert!(f_txt.is_dir());
        }

        #[test]
        fn a_relative_target_starts_from_the_other_panel() {
            let (_t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::F(5));
            if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
                *value = "sub".into();
                *cursor = 3;
            }
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            assert_eq!(scps(&f)[0].1, "prod-web:/srv/data/sub/.hdir-xfer.ABC123");
        }

        #[test]
        fn mkdir_and_rename_prompts_are_dropped_when_the_panel_changed() {
            for key in [KeyCode::F(7), KeyCode::F(2)] {
                let (_t, mut app, f) = env();
                remote_has(&f, &[]);
                alt(&mut app, 1);
                press(&mut app, KeyCode::Down);
                press(&mut app, KeyCode::Enter);
                cursor_to(&mut app, "f.txt");
                press(&mut app, key);
                assert!(app.dialog.is_some(), "{key:?}");
                wait_remote(&mut app);
                assert!(app.panels[0].location.is_remote());
                type_str(&mut app, "x");
                press(&mut app, KeyCode::Enter);
                assert!(app.task.is_none(), "{key:?}: nothing runs on the server");
                assert!(
                    app.status.as_deref().is_some_and(|s| s.contains("바뀌어")),
                    "{key:?}: {:?}",
                    app.status
                );
            }
        }

        #[test]
        fn a_transfer_prompt_is_dropped_when_its_panels_changed_meanwhile() {
            let (t, mut app, f) = env();
            remote_has(&f, &[]);
            // the left panel starts connecting; F6 on a local file meanwhile
            alt(&mut app, 1);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert!(!app.panels[0].location.is_remote(), "still local");
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::F(6));
            assert!(matches!(
                app.dialog,
                Some((_, PendingAction::Transfer { .. }))
            ));
            wait_remote(&mut app);
            assert!(app.panels[0].location.is_remote(), "the connect landed");
            press(&mut app, KeyCode::Enter);
            assert!(app.job.is_none(), "nothing runs on the new server");
            assert!(
                app.status.as_deref().is_some_and(|s| s.contains("바뀌어")),
                "{:?}",
                app.status
            );
            assert!(t.path().join("f.txt").exists());
            assert!(scps(&f).is_empty());
        }

        #[test]
        fn f6_from_remote_deletes_the_source_after_the_download() {
            let (t, mut app, f) = env();
            remote_has(&f, &[]);
            connect_prod(&mut app);
            // An older local copy: the conflict is answered Overwrite.
            fs::write(t.path().join("a.txt"), "old").unwrap();
            cursor_to(&mut app, "a.txt");
            press(&mut app, KeyCode::F(6));
            press(&mut app, KeyCode::Enter);
            // the local copy already exists: conflict → overwrite
            assert!(matches!(
                app.dialog,
                None | Some((_, PendingAction::Conflict))
            ));
            let start = Instant::now();
            while app.job.is_some() {
                if matches!(app.dialog, Some((_, PendingAction::Conflict))) {
                    press(&mut app, KeyCode::Left); // default is Skip; pick Overwrite
                    press(&mut app, KeyCode::Enter);
                }
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(
                app.status.as_deref(),
                Some("이동 완료: 1개 · 덮어쓴 파일 1개는 되돌릴 수 없음")
            );
            assert_eq!(fs::read(t.path().join("a.txt")).unwrap(), b"new");
            let rm: Vec<String> = cmds(&f)
                .into_iter()
                .filter(|c| c.contains("rm -rf"))
                .collect();
            assert_eq!(rm.len(), 1, "{rm:?}");
        }

        #[test]
        fn an_existing_remote_name_opens_the_conflict_dialog() {
            let (_t, mut app, f) = env();
            remote_has(&f, &["/srv/data/f.txt"]);
            connect_prod(&mut app);
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            let start = Instant::now();
            while !matches!(app.dialog, Some((_, PendingAction::Conflict))) {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5), "no conflict");
                std::thread::sleep(Duration::from_millis(2));
            }
            press(&mut app, KeyCode::Enter); // default: Skip
            wait_job(&mut app);
            assert!(scps(&f).is_empty());
            assert_eq!(app.status.as_deref(), Some("복사 완료: 0개, 건너뜀 1개"));
        }

        #[test]
        fn a_transfer_on_a_dead_connection_is_refused_up_front() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            app.panels[1].location.session().unwrap().set_alive(false);
            press(&mut app, KeyCode::Tab);
            cursor_to(&mut app, "f.txt");
            press(&mut app, KeyCode::F(5));
            assert_eq!(app.status.as_deref(), Some(disconnected_msg()));
            assert!(app.dialog.is_none() && app.job.is_none());
        }

        #[test]
        fn a_favorite_chosen_on_a_remote_panel_is_checked_off_the_ui_thread() {
            let (t, mut app, _f) = env();
            connect_prod(&mut app);
            assert_eq!(app.active, 1);
            let there = crate::platform::canonicalize(&t.path().join("adir")).unwrap();
            app.favorites = hot(vec![t.path().join("gone"), there.clone()]);
            press(&mut app, KeyCode::F(11));
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            assert!(
                app.panels[1].location.is_remote(),
                "not decided on the UI thread"
            );
            assert_eq!(app.status, None, "the check runs on a worker");
            let start = Instant::now();
            while app.status.is_none() {
                assert!(start.elapsed() < Duration::from_secs(5));
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(
                app.status.as_deref().unwrap().contains("열 수 없음"),
                "{:?}",
                app.status
            );
            assert!(app.panels[1].location.is_remote(), "the panel stays");
            // a folder that exists but cannot be listed also keeps the panel
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let locked = t.path().join("locked");
                fs::create_dir(&locked).unwrap();
                fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
                if fs::read_dir(&locked).is_err() {
                    app.status = None;
                    app.go_to_place(locked.clone());
                    let start = Instant::now();
                    while app.status.is_none() {
                        assert!(start.elapsed() < Duration::from_secs(5));
                        app.tick();
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    assert!(
                        app.panels[1].location.is_remote(),
                        "locked: the panel stays"
                    );
                }
                fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
            }
            press(&mut app, KeyCode::F(11));
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            let start = Instant::now();
            while app.panels[1].location.is_remote() || app.panels[1].loading.is_some() {
                assert!(start.elapsed() < Duration::from_secs(5));
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert_eq!(app.panels[1].cwd, there);
        }

        #[test]
        fn a_pair_cannot_be_saved_from_a_remote_panel_but_replaces_it_when_chosen() {
            let (t, mut app, _f) = env();
            let (l, r) = (t.path().join("adir"), t.path().join("bdir"));
            let (l, r) = (
                crate::platform::canonicalize(&l).unwrap(),
                crate::platform::canonicalize(&r).unwrap(),
            );
            connect_prod(&mut app);
            assert!(app.panels[1].location.is_remote());
            press(&mut app, KeyCode::F(11));
            press(&mut app, KeyCode::Char('p'));
            assert!(app.favorites.is_empty());
            assert!(
                app.status
                    .as_deref()
                    .unwrap()
                    .contains("아직 지원하지 않음"),
                "{:?}",
                app.status
            );
            // choosing one leaves the server, like a plain favorite does
            app.favorites =
                crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::pair(
                    &l, &r, None,
                )]);
            press(&mut app, KeyCode::F(11));
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Enter);
            tick_until(&mut app, |a| {
                a.pair_wanted.is_none()
                    && !a.panels[1].location.is_remote()
                    && a.panels.iter().all(|p| p.loading.is_none())
            });
            assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&l, &r));
        }

        #[test]
        fn a_pair_check_that_ends_after_a_connect_moves_nothing() {
            let (t, mut app, _f) = env();
            let (l, r) = (t.path().join("adir"), t.path().join("bdir"));
            app.favorites =
                crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::pair(
                    &l, &r, None,
                )]);
            let (open, _) = hold_checks(&mut app);
            app.go_to_entry(app.favorites.entries()[0].clone());
            connect_prod(&mut app);
            assert!(app.panels[1].location.is_remote());
            open();
            tick_until(&mut app, |a| a.pair_wanted.is_none());
            wait_remote(&mut app);
            assert!(app.panels[1].location.is_remote(), "the server stays");
            assert_ne!(app.panels[0].cwd, l);
        }

        #[test]
        fn only_the_latest_pair_chosen_is_applied() {
            for first_late in [true, false] {
                let (t, mut app, _f) = env();
                let mk = |n: &str| {
                    let d = t.path().join(n);
                    fs::create_dir(&d).unwrap();
                    crate::platform::canonicalize(&d).unwrap()
                };
                let (a1, a2, b1, b2) = (mk("a1"), mk("a2"), mk("b1"), mk("b2"));
                app.favorites = crate::places::Hotlist::from_entries(vec![
                    crate::places::HotEntry::pair(&a1, &a2, None),
                    crate::places::HotEntry::pair(&b1, &b2, None),
                ]);
                let (go, _) = held_checks(&mut app);
                app.go_to_entry(app.favorites.entries()[0].clone());
                app.go_to_entry(app.favorites.entries()[1].clone());
                let order = if first_late {
                    ["b1", "b2", "a1", "a2"]
                } else {
                    ["a1", "a2", "b1", "b2"]
                };
                for n in order {
                    go(n);
                }
                tick_until(&mut app, |a| a.pair_wanted.is_none());
                tick_until(&mut app, |a| a.panels.iter().all(|p| p.loading.is_none()));
                assert_eq!((&app.panels[0].cwd, &app.panels[1].cwd), (&b1, &b2));
            }
        }

        /// A check that answers only when told to: `go(name)` lets the folder
        /// `name` answer. Also: the folders asked about, in order.
        fn held_checks(app: &mut App) -> (impl Fn(&str) + use<>, Arc<Mutex<Vec<String>>>) {
            let open = Arc::new((Mutex::new(Vec::<String>::new()), std::sync::Condvar::new()));
            let asked = Arc::new(Mutex::new(Vec::new()));
            let (o, a) = (Arc::clone(&open), Arc::clone(&asked));
            app.place_check = Arc::new(move |dir| {
                let name = dir.file_name().unwrap().to_string_lossy().into_owned();
                a.lock().unwrap().push(name.clone());
                let g = o.0.lock().unwrap();
                let limit = Duration::from_secs(10);
                drop(o.1.wait_timeout_while(g, limit, |v| !v.contains(&name)));
                true
            });
            let go = move |name: &str| {
                open.0.lock().unwrap().push(name.into());
                open.1.notify_all();
            };
            (go, asked)
        }

        /// Tick until `done`.
        fn tick_until(app: &mut App, done: impl Fn(&App) -> bool) {
            let start = Instant::now();
            while !done(app) {
                assert!(start.elapsed() < Duration::from_secs(5));
                app.tick();
                std::thread::sleep(Duration::from_millis(2));
            }
        }

        #[test]
        fn only_the_latest_place_chosen_on_a_remote_panel_is_applied() {
            for first_late in [true, false] {
                let (t, mut app, _f) = env();
                connect_prod(&mut app);
                let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
                let (go, _) = held_checks(&mut app);
                app.go_to_place(t.path().join("adir"));
                app.go_to_place(b.clone());
                let order = if first_late {
                    ["bdir", "adir"]
                } else {
                    ["adir", "bdir"]
                };
                go(order[0]);
                tick_until(&mut app, |a| a.place_asked.len() == 1);
                assert_eq!(app.panels[1].location.is_remote(), !first_late);
                go(order[1]);
                tick_until(&mut app, |a| a.place_asked.is_empty());
                tick_until(&mut app, |a| {
                    !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
                });
                assert_eq!(app.panels[1].cwd, b, "the second choice wins");
            }
        }

        #[test]
        fn folders_that_do_not_answer_never_pile_up_checks() {
            let (t, mut app, _f) = env();
            connect_prod(&mut app);
            let (go, asked) = held_checks(&mut app);
            let dead = |i: usize| t.path().join(format!("dead{i}"));
            for i in 0..PLACE_CHECKS + 3 {
                app.go_to_place(dead(i));
            }
            let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
            app.go_to_place(b.clone());
            assert_eq!(app.place_asked.len(), PLACE_CHECKS);
            assert!(app.status.as_deref().unwrap().contains("기다리는"));
            go("bdir");
            go("dead0"); // one answers: the latest choice takes its turn
            tick_until(&mut app, |a| {
                !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
            });
            assert_eq!(app.panels[1].cwd, b);
            assert_eq!(app.place_asked.len(), PLACE_CHECKS - 1);
            // each has its own thread: let them all have started
            tick_until(&mut app, |_| asked.lock().unwrap().len() > PLACE_CHECKS);
            let asked = asked.lock().unwrap().clone();
            assert_eq!(asked.len(), PLACE_CHECKS + 1, "{asked:?}");
            assert_eq!(app.status, None);
            for i in 1..PLACE_CHECKS {
                go(&format!("dead{i}"));
            }
            tick_until(&mut app, |a| a.place_asked.is_empty());
            assert_eq!(app.panels[1].cwd, b, "late answers change nothing");
        }

        #[test]
        fn choosing_a_dead_folder_again_asks_about_it_once() {
            let (t, mut app, _f) = env();
            connect_prod(&mut app);
            let (go, asked) = held_checks(&mut app);
            for _ in 0..PLACE_CHECKS + 2 {
                app.go_to_place(t.path().join("dead"));
            }
            assert_eq!(app.place_asked.len(), 1);
            let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
            go("bdir");
            app.go_to_place(b.clone());
            tick_until(&mut app, |a| {
                !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
            });
            assert_eq!(app.panels[1].cwd, b, "a healthy one opens at once");
            go("dead");
            tick_until(&mut app, |a| a.place_asked.is_empty());
            assert_eq!(app.panels[1].cwd, b);
            assert_eq!(asked.lock().unwrap().len(), 2);
        }

        #[test]
        fn a_choice_made_during_a_load_outlives_it() {
            let (t, mut app, _f) = env();
            connect_prod(&mut app);
            let (go, _) = held_checks(&mut app);
            let b = crate::platform::canonicalize(&t.path().join("bdir")).unwrap();
            let sub = app.panels[1].cwd.join("sub");
            let load = app.panels[1].begin_reload(u64::MAX, None);
            app.panels[1].loading = Some(LoadRequest {
                dir: sub.clone(),
                ..load
            });
            app.go_to_place(b.clone());
            app.panels[1].loading = None;
            app.panels[1].cwd = sub; // the load landed first
            go("bdir");
            tick_until(&mut app, |a| {
                !a.panels[1].location.is_remote() && a.panels[1].loading.is_none()
            });
            assert_eq!(app.panels[1].cwd, b);
        }

        #[test]
        fn a_choice_is_void_once_the_panel_moved_on() {
            let (t, mut app, _f) = env();
            connect_prod(&mut app);
            let (go, asked) = held_checks(&mut app);
            for i in 0..PLACE_CHECKS {
                app.go_to_place(t.path().join(format!("dead{i}")));
            }
            app.go_to_place(t.path().join("bdir"));
            app.panels[1].cwd = "/elsewhere".into();
            app.status = Some("copy failed".into());
            for i in 0..PLACE_CHECKS {
                go(&format!("dead{i}"));
            }
            tick_until(&mut app, |a| a.place_asked.is_empty());
            assert!(app.panels[1].location.is_remote());
            assert_eq!(app.place_wanted, None);
            assert!(!asked.lock().unwrap().contains(&"bdir".to_string()));
            assert_eq!(
                app.status.as_deref(),
                Some("copy failed"),
                "not ours to clear"
            );
        }

        #[test]
        fn the_tree_is_for_local_panels_for_now() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            press_mods(&mut app, KeyCode::F(10), KeyModifiers::ALT);
            assert!(app.tree.is_none());
            assert!(
                app.status.as_deref().unwrap().contains("원격"),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn finding_files_is_for_local_panels_for_now() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT);
            assert!(app.dialog.is_none() && app.search.is_none());
            assert!(
                app.status.as_deref().unwrap().contains("원격"),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn each_panel_gets_its_server_theme() {
            let (_t, mut app, _f) = env();
            connect_prod(&mut app);
            assert_eq!(app.panel_theme(1).name, "mdir-red");
            assert_eq!(app.panel_theme(0).name, app.theme.name);
            let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
            t.draw(|f| app.draw(f)).unwrap();
            let buf = t.backend().buffer().clone();
            let red = crate::theme::builtin("mdir-red").unwrap();
            assert_eq!(buf[(75, 8)].bg, red.bg, "remote panel");
            assert_ne!(buf[(10, 8)].bg, red.bg, "local panel");
            assert_eq!(
                buf[(5, 2)].fg,
                red.border,
                "the frame lines follow the active remote panel"
            );
        }

        #[test]
        fn remote_without_theme_rule_uses_the_global_theme() {
            let (_t, mut app, _f) = env();
            app.settings.config.servers.clear();
            submit(&mut app, "ssh web:/srv/data");
            wait_remote(&mut app);
            assert_eq!(app.panel_theme(0).name, app.theme.name);
        }

        #[test]
        fn exit_cwd_ignores_remote_panels() {
            let (_t, mut app, _f) = env();
            let local = app.panels[1].cwd.clone();
            app.set_mode(Mode::Dev);
            connect_prod(&mut app);
            assert_eq!(app.exit_cwd(), Some(local.as_path()));
            assert!(app.preview_target().is_none());
        }
    }

    #[test]
    fn configure_reads_ssh_config_hosts_for_the_picker() {
        let (t, mut app) = fixture();
        let cfg = t.path().join("ssh_config");
        fs::write(&cfg, "Host web\n  HostName web.example.com\n  User choi\n").unwrap();
        app.ssh_config_path = Some(cfg);
        app.configure(None, Some("truecolor"));
        assert_eq!(app.ssh_hosts.len(), 1);
        assert_eq!(app.ssh_hosts[0].alias, "web");
    }

    /// Connect the left panel to a fake server on Windows, whose ssh cannot
    /// keep a connection: each command logs in by itself.
    #[cfg(windows)]
    fn connect_on_windows(
        respond: impl Fn(&[String], &str) -> crate::session::CmdOutput + Send + Sync + 'static,
    ) -> (TempDir, App, Arc<crate::testutil::FakeCmd>) {
        let (t, mut app) = fixture();
        let fake = crate::testutil::FakeCmd::new(move |a| {
            respond(a, crate::testutil::remote_cmd(a).unwrap_or_default())
        });
        app.cmd = fake.clone();
        app.drives.clear(); // the server is then item 1
        assert!(
            app.control_path.as_os_str().is_empty(),
            "no ControlMaster here"
        );
        app.settings.config.servers = vec![crate::servers::ServerConfig {
            name: Some("prod".into()),
            host: Some("prod-web".into()),
            path: Some("/srv/data".into()),
            ..Default::default()
        }];
        press_mods(&mut app, KeyCode::F(2), KeyModifiers::ALT);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        let start = Instant::now();
        while app.is_connecting() || app.panels.iter().any(|p| p.loading.is_some()) {
            assert!(start.elapsed() < Duration::from_secs(5), "remote timeout");
            app.tick();
            if app.has_pending_master() {
                app.run_master(|f| Ok(f()));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        app.tick();
        (t, app, fake)
    }

    #[cfg(windows)]
    #[test]
    fn ssh_connects_on_windows_without_a_master() {
        use crate::testutil::ok;
        let (_t, app, fake) = connect_on_windows(|_, c| {
            if c == "uname -s" {
                ok("Linux\n")
            } else if c.contains("$PWD") {
                ok("/srv/data\0")
            } else if c.starts_with("cd -- ") {
                ok("f\t5\t1700000000.0\t644\t\t한글 a.txt\0")
            } else {
                ok("")
            }
        });
        let p = app.panels.iter().find(|p| p.location.session().is_some());
        let p = p.unwrap_or_else(|| panic!("not connected: {:?}", app.status));
        assert_eq!(p.cwd, PathBuf::from("/srv/data"));
        assert!(p.entries.iter().any(|e| e.name == "한글 a.txt"));
        let log = fake.log.lock().unwrap();
        assert!(log.iter().any(|a| a[0] == "ssh"), "{log:?}");
        for a in log.iter() {
            let master = a
                .iter()
                .any(|x| x.contains("Control") || x == "-O" || x == "-M");
            assert!(!master, "{a:?}");
        }
    }

    /// A password typed on the terminal lets one command in, not the ones
    /// after it: the message says what is needed.
    #[cfg(windows)]
    #[test]
    fn a_password_login_on_windows_asks_for_a_key() {
        let (_t, app, fake) = connect_on_windows(|a, _| {
            if a.iter().any(|x| x == "BatchMode=yes") {
                crate::testutil::fail(255, "Permission denied (password).\n")
            } else {
                crate::testutil::ok("")
            }
        });
        assert!(app.panels.iter().all(|p| p.location.session().is_none()));
        let s = app.status.clone().unwrap_or_default();
        assert!(
            s.contains("Permission denied") && s.contains("ssh-agent"),
            "{s}"
        );
        let log = fake.log.lock().unwrap();
        let typed = |a: &&Vec<String>| !a.iter().any(|x| x == "BatchMode=yes");
        assert_eq!(log.iter().filter(typed).count(), 1, "asked once: {log:?}");
    }

    // ---- English UI ----

    #[test]
    fn english_job_summary_and_conflict_dialog() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut r = OpReport::failed("");
            r.outcome = OpOutcome::Done;
            r.copied = 3;
            r.skipped = 1;
            assert_eq!(job_summary(JobKind::Copy, &r), "Copied 3 items, 1 skipped");
            r.outcome = OpOutcome::Cancelled;
            assert_eq!(job_summary(JobKind::Move, &r), "Cancelled (3 done)");
            let d = conflict_dialog(std::path::Path::new("/x/a b.txt"), "");
            let text = format!("{d:?}");
            assert!(text.contains("Confirm overwrite"), "{text}");
            assert!(text.contains("Already exists: a b.txt"), "{text}");
        });
    }

    #[test]
    fn english_screen_titles_and_messages() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app) = fixture();
            press(&mut app, KeyCode::F(1));
            assert_eq!(app.screen.as_ref().unwrap().title, "Help");
            app.screen = None;
            app.open_warnings();
            assert_eq!(app.screen.as_ref().unwrap().title, "Config warnings");
            assert!(page_text(&app).contains("No warnings"));
            app.screen = None;
            press(&mut app, KeyCode::F(7));
            let text = format!("{:?}", app.dialog.as_ref().unwrap().0);
            assert!(text.contains("New folder"), "{text}");
            assert!(text.contains("Folder name:"), "{text}");
        });
    }

    /// The whole screen without what differs between runs and machines: every
    /// digit is `0` and the original path `<path>`.
    fn stable_text(app: &mut App, w: u16, h: u16) -> String {
        // noon here, in any time zone, on 2001-09-12 (a Wednesday)
        app.clock = || {
            let utc = 1_000_296_000;
            let at = crate::clock::local(utc).unwrap();
            let hours = (i64::from(at.day) - 12) * 24 + i64::from(at.hour) - 12;
            let off = hours * 3600 + i64::from(at.minute) * 60;
            std::time::UNIX_EPOCH + Duration::from_secs((utc - off).unsigned_abs())
        };
        for p in &mut app.panels {
            p.cwd = "/w".into();
            p.space = None;
            for e in &mut p.entries {
                e.modified = None;
            }
        }
        draw_text(app, w, h)
            .lines()
            .map(|row| {
                assert_eq!(unicode_width::UnicodeWidthStr::width(row), w as usize);
                let row: String = row
                    .chars()
                    .map(|c| if c.is_ascii_digit() { '0' } else { c })
                    .collect();
                match row.split_once("Original: ") {
                    Some((head, _)) => format!("{head}Original: <path>"),
                    None => row.trim_end().to_string(),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn english_full_screens_at_normal_and_narrow_sizes() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_tmp, mut app, fake) = fixture_trash();
            let root = app.panels[0].cwd.clone();
            app.undo();
            assert_eq!(stable_text(&mut app, 80, 24), [
                    "0Rename  │0View    │0Edit    │0Copy    │0Move    │0Mkdir   │0Del     │0Menu",
                    " Path /w                                 Path /w",
                    "────────────────────────────────────────────────────────────────────────────────",
                    "..            [ UpDir ]                ▲..            [ UpDir ]                ▲",
                    "adir         [ SubDir ]                 adir         [ SubDir ]",
                    "f        txt         0B                 f        txt         0B",
                    "g        txt         0B                 g        txt         0B",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "                                       ▼                                       ▼",
                    "────────────────────────────────────────────────────────────────────────────────",
                    " Nothing to undo",
                    " Parent │ 00-00-00 │ Wed │ 00:00pm │                           │F0=Help│F00=Quit",
                ]
                .join("\n"));
            assert_eq!(
                stable_text(&mut app, 40, 12),
                [
                    "0Re…│0Vi…│0Ed…│0Co…│0Mo…│0Mk…│0Del│0Menu",
                    " Path /w             Path /w",
                    "────────────────────────────────────────",
                    "..        [ UpDir ]▲..        [ UpDir ]▲",
                    "adir     [ SubDir ] adir     [ SubDir ]",
                    "f.txt            0B f.txt            0B",
                    "g.txt            0B g.txt            0B",
                    "",
                    "                   ▼                   ▼",
                    "────────────────────────────────────────",
                    " Nothing to undo",
                    " Parent │ 00-00-00 │   │F0=Help│F00=Quit",
                ]
                .join("\n")
            );
            app.panels[0].cwd = root.clone();
            app.panels[1].cwd = root.clone();
            trash_files(&fake, &[root.join("f.txt")]);
            alt_f8(&mut app);
            wait_idle(&mut app);
            assert_eq!(stable_text(&mut app, 80, 24), [
                    "0        │0        │0        │0Restore │0        │0        │0Purge   │EscBack",
                    " Path Trash                              Path /w",
                    "────────────────────────────────────────────────────────────────────────────────",
                    " f.txt         0000-00-00 00:00      0B▲..            [ UpDir ]                ▲",
                    "                                        adir         [ SubDir ]",
                    "                                        f        txt         0B",
                    "                                        g        txt         0B",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "",
                    "                                       ▼                                       ▼",
                    "────────────────────────────────────────────────────────────────────────────────",
                    " Original: <path>",
                    " 00-00-00 │ Wed │ 00:00pm │                                            │F00=Quit",
                ]
                .join("\n"));
            assert_eq!(
                stable_text(&mut app, 40, 12),
                [
                    "0   │0   │0   │0Re…│0   │0   │0Pu…│EscB…",
                    " Path Trash          Path /w",
                    "────────────────────────────────────────",
                    " f.txt             ▲..        [ UpDir ]▲",
                    "                    adir     [ SubDir ]",
                    "                    f.txt            0B",
                    "                    g.txt            0B",
                    "",
                    "                   ▼                   ▼",
                    "────────────────────────────────────────",
                    " Original: <path>",
                    " 00-00-00 │ Wed │ 00:00pm │    │F00=Quit",
                ]
                .join("\n")
            );
        });
    }

    #[test]
    fn english_menu_and_nothing_to_undo_status() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let (_t, mut app) = fixture();
            app.open_main_menu();
            let menu = format!("{:?}", app.menu.as_ref().unwrap().menu);
            assert!(menu.contains("Choose theme"), "{menu}");
            app.menu = None;
            app.undo();
            assert_eq!(app.status.as_deref(), Some("Nothing to undo"));
        });
    }

    // ---- HDIR-152: browsing archives ----

    mod archive_app {
        use super::*;
        use std::io::Write;

        const READ_ONLY: &str = "압축 파일 안에서는 읽기만 가능";

        pub(super) fn make_zip(path: &Path) {
            let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
            let o = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file("readme.txt", o).unwrap();
            w.write_all("hello 안녕".as_bytes()).unwrap();
            w.start_file("docs/guide.md", o).unwrap();
            w.write_all(b"# guide").unwrap();
            w.start_file("docs/sub dir/it's.txt", o).unwrap();
            w.write_all(b"quote").unwrap();
            w.start_file("docs/.dot", o).unwrap();
            w.write_all(b"hidden").unwrap();
            w.add_directory("docs/empty/", o).unwrap();
            w.finish().unwrap();
        }

        /// Left: a folder with `a.zip`; right: an empty folder.
        fn env() -> (TempDir, App) {
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("src");
            let dst = tmp.path().join("dst");
            fs::create_dir(&src).unwrap();
            fs::create_dir(&dst).unwrap();
            fs::write(src.join("plain.txt"), "p").unwrap();
            make_zip(&src.join("a.zip"));
            let app = App::new(src, dst);
            (tmp, app)
        }

        fn open_zip(app: &mut App) {
            cursor_to(app, "a.zip");
            press(app, KeyCode::Enter);
            settle(app);
        }

        fn names(app: &App) -> Vec<String> {
            app.active_panel()
                .entries
                .iter()
                .map(|e| e.name.clone())
                .collect()
        }

        fn enter_folder(app: &mut App, name: &str) {
            cursor_to(app, name);
            press(app, KeyCode::Enter);
            settle(app);
        }

        #[test]
        fn enter_opens_the_archive_and_the_title_shows_the_inner_path() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            open_zip(&mut app);
            assert!(app.panels[0].location.is_archive());
            assert_eq!(app.panels[0].cwd, src.join("a.zip"));
            assert_eq!(names(&app), vec!["..", "docs", "readme.txt"]);
            enter_folder(&mut app, "docs");
            assert_eq!(app.panels[0].cwd, src.join("a.zip").join("docs"));
            assert_eq!(names(&app), vec!["..", "empty", "sub dir", "guide.md"]);
            let rows = draw_app(&mut app, 100, 12);
            let want = format!("a.zip{}docs", std::path::MAIN_SEPARATOR);
            assert!(rows.iter().any(|r| r.contains(&want)), "{rows:?}");
            // the other panel is untouched
            assert!(!app.panels[1].location.is_archive());
        }

        #[test]
        fn dotted_names_follow_the_hidden_toggle() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            enter_folder(&mut app, "docs");
            assert!(!names(&app).contains(&".dot".to_string()));
            app.panel_action(Action::ToggleHidden);
            settle(&mut app);
            assert!(names(&app).contains(&".dot".to_string()));
            assert!(app.panels[0].location.is_archive());
        }

        #[test]
        fn leaving_lands_on_the_archive_file() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            open_zip(&mut app);
            enter_folder(&mut app, "docs");
            enter_folder(&mut app, "sub dir");
            press(&mut app, KeyCode::Backspace);
            settle(&mut app);
            assert_eq!(name_at(&app, 0), "sub dir", "back on the folder it left");
            press(&mut app, KeyCode::Backspace);
            settle(&mut app);
            assert_eq!(name_at(&app, 0), "docs");
            assert!(app.panels[0].location.is_archive());
            assert_eq!(app.panels[0].cwd, src.join("a.zip"), "the root");
            // `..` on the top row leaves the archive
            cursor_to(&mut app, "..");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            assert_eq!(app.panels[0].location, Location::Local);
            assert_eq!(app.panels[0].cwd, src);
            assert_eq!(name_at(&app, 0), "a.zip");
        }

        #[test]
        fn backspace_at_the_top_leaves_too() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            open_zip(&mut app);
            press(&mut app, KeyCode::Backspace);
            settle(&mut app);
            assert_eq!(app.panels[0].location, Location::Local);
            assert_eq!(app.panels[0].cwd, src);
            assert_eq!(name_at(&app, 0), "a.zip");
        }

        #[test]
        fn tar_gz_opens_too() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            let f = fs::File::create(src.join("b.tar.gz")).unwrap();
            let mut b = tar::Builder::new(flate2::write::GzEncoder::new(
                f,
                flate2::Compression::default(),
            ));
            let mut h = tar::Header::new_gnu();
            h.set_size(2);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, "x/y z.txt", &b"hi"[..]).unwrap();
            b.into_inner().unwrap().finish().unwrap();
            app.panels[0].reload();
            cursor_to(&mut app, "b.tar.gz");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            assert!(app.panels[0].location.is_archive());
            enter_folder(&mut app, "x");
            assert_eq!(names(&app), vec!["..", "y z.txt"]);
        }

        #[test]
        fn a_broken_archive_stays_a_file_with_an_error() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            fs::write(src.join("bad.zip"), "nope").unwrap();
            app.panels[0].reload();
            cursor_to(&mut app, "bad.zip");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            assert_eq!(app.panels[0].location, Location::Local);
            assert_eq!(app.panels[0].cwd, src);
            assert!(app.status.is_some());
        }

        #[test]
        fn a_rule_for_the_extension_beats_browsing() {
            let (_t, mut app) = env();
            app.settings.assoc = crate::assoc::AssocTable::from_rules(vec![AssocRule {
                ext: Some(vec!["zip".into()]),
                glob: None,
                cmd: "true {}".into(),
                wait: false,
                background: false,
                name: None,
            }])
            .0;
            cursor_to(&mut app, "a.zip");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            assert_eq!(app.panels[0].location, Location::Local);
            assert!(app.has_pending_run(), "the rule ran, not the browser");
        }

        #[test]
        fn f3_and_enter_view_an_entry_from_a_temp_copy() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            open_view(&mut app, "readme.txt");
            settle_view(&mut app);
            let v = app.viewer.as_ref().unwrap();
            assert_eq!(v.path.file_name().unwrap(), "readme.txt");
            assert_eq!(text_of(v), "hello 안녕");
            press(&mut app, KeyCode::Esc);
            assert!(app.viewer.is_none());
            // the archive is still what the panel shows
            assert!(app.panels[0].location.is_archive());
            cursor_to(&mut app, "readme.txt");
            press(&mut app, KeyCode::Enter);
            settle_view(&mut app);
            assert_eq!(text_of(app.viewer.as_ref().unwrap()), "hello 안녕");
        }

        #[test]
        fn viewing_an_encrypted_entry_says_it_is_not_supported() {
            let (t, mut app) = env();
            let p = app.panels[0].cwd.join("a.zip");
            let mut b = fs::read(&p).unwrap();
            for i in 0..b.len().saturating_sub(10) {
                if b[i..i + 4] == [0x50, 0x4b, 0x03, 0x04] {
                    b[i + 6] |= 1;
                } else if b[i..i + 4] == [0x50, 0x4b, 0x01, 0x02] {
                    b[i + 8] |= 1;
                }
            }
            fs::write(&p, b).unwrap();
            let _ = t;
            open_zip(&mut app);
            open_view(&mut app, "readme.txt");
            settle_view(&mut app);
            let c = format!("{:?}", app.viewer.as_ref().unwrap().content);
            assert!(c.contains("암호화된 항목은 지원하지 않음"), "{c}");
        }

        fn pick(app: &mut App, names: &[&str]) {
            for n in names {
                cursor_to(app, n);
                press(app, KeyCode::Char(' '));
            }
        }

        #[test]
        fn f5_extracts_files_and_folders_to_the_other_panel() {
            let (_t, mut app) = env();
            let dst = app.panels[1].cwd.clone();
            open_zip(&mut app);
            pick(&mut app, &["docs", "readme.txt"]);
            press(&mut app, KeyCode::F(5));
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Input { value, .. } => assert_eq!(Path::new(value), dst),
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Enter);
            // the entries leave the selection at confirmation, not at the end
            assert!(app.panels[0].selected.is_empty(), "cleared when confirmed");
            wait_job(&mut app);
            assert_eq!(
                fs::read_to_string(dst.join("readme.txt")).unwrap(),
                "hello 안녕"
            );
            assert_eq!(
                fs::read_to_string(dst.join("docs/sub dir/it's.txt")).unwrap(),
                "quote"
            );
            assert!(dst.join("docs/empty").is_dir());
            assert!(
                app.status.as_deref().unwrap().contains("복사 완료: 2개"),
                "{:?}",
                app.status
            );
            assert!(
                app.panels[0].selected.is_empty(),
                "done ones are unselected"
            );
            assert!(app.panels[0].location.is_archive());
            settle(&mut app);
            assert!(app.panels[1].entries.iter().any(|e| e.name == "readme.txt"));
        }

        #[test]
        fn f5_extracts_from_a_folder_inside_and_to_a_typed_path() {
            let (t, mut app) = env();
            open_zip(&mut app);
            enter_folder(&mut app, "docs");
            cursor_to(&mut app, "sub dir");
            press(&mut app, KeyCode::F(5));
            let other = t.path().join("typed 한글");
            fs::create_dir(&other).unwrap();
            let initial = match &app.dialog.as_ref().unwrap().0 {
                Dialog::Input { value, .. } => value.chars().count(),
                d => panic!("{d:?}"),
            };
            for _ in 0..initial {
                press(&mut app, KeyCode::Backspace);
            }
            for c in other.to_string_lossy().chars() {
                press(&mut app, KeyCode::Char(c));
            }
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            let got = fs::read_to_string(other.join("sub dir/it's.txt"));
            assert_eq!(got.ok().as_deref(), Some("quote"), "{:?}", app.status);
        }

        #[test]
        fn an_existing_file_asks_before_it_is_replaced() {
            let (_t, mut app) = env();
            let dst = app.panels[1].cwd.clone();
            fs::write(dst.join("readme.txt"), "OLD").unwrap();
            open_zip(&mut app);
            cursor_to(&mut app, "readme.txt");
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
            press(&mut app, KeyCode::Char('s'));
            wait_job(&mut app);
            assert_eq!(fs::read_to_string(dst.join("readme.txt")).unwrap(), "OLD");
            // and the same again, replacing it this time
            cursor_to(&mut app, "readme.txt");
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            press(&mut app, KeyCode::Char('o'));
            wait_job(&mut app);
            assert_eq!(
                fs::read_to_string(dst.join("readme.txt")).unwrap(),
                "hello 안녕"
            );
        }

        #[test]
        fn everything_that_changes_files_is_refused() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            cursor_to(&mut app, "readme.txt");
            let before = names(&app);
            for key in [KeyCode::F(6), KeyCode::F(7), KeyCode::F(8), KeyCode::F(4)] {
                app.status = None;
                press(&mut app, key);
                assert_eq!(app.status.as_deref(), Some(READ_ONLY), "{key:?}");
                assert!(app.dialog.is_none(), "{key:?}");
            }
            for action in [
                Action::Move,
                Action::Mkdir,
                Action::Rename,
                Action::Delete,
                Action::Edit,
                Action::MultiRename,
                Action::CompareDirs,
                Action::CompareFiles,
                Action::FindFiles,
                Action::Undo,
                Action::TrashView,
            ] {
                app.status = None;
                app.panel_action(action);
                assert_eq!(app.status.as_deref(), Some(READ_ONLY), "{action:?}");
                assert!(app.dialog.is_none() && app.rename.is_none(), "{action:?}");
                assert!(app.search.is_none() && app.compare.is_none() && app.dircmp.is_none());
            }
            assert_eq!(names(&app), before);
            assert!(app.job.is_none() && app.task.is_none());
        }

        #[test]
        fn what_needs_a_real_folder_says_it_is_not_supported() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            for action in [Action::CommandLine, Action::OpenWith, Action::Tree] {
                app.status = None;
                app.panel_action(action);
                assert_eq!(
                    app.status.as_deref(),
                    Some("압축 파일 안에서는 지원하지 않음"),
                    "{action:?}"
                );
                assert!(app.cmdline.is_none() && app.menu.is_none() && app.tree.is_none());
            }
        }

        #[test]
        fn nothing_can_be_copied_or_moved_into_an_archive() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            press(&mut app, KeyCode::Tab);
            // the other (right) panel has no files, so give it one
            let dst = app.panels[1].cwd.clone();
            fs::write(dst.join("x.txt"), "x").unwrap();
            app.panels[1].reload();
            press(&mut app, KeyCode::Tab);
            // now the archive is on the right: swap the roles
            app.panels.swap(0, 1);
            app.active = 0;
            assert!(!app.panels[0].location.is_archive());
            assert!(app.panels[1].location.is_archive());
            cursor_to(&mut app, "x.txt");
            for key in [KeyCode::F(5), KeyCode::F(6)] {
                app.status = None;
                press(&mut app, key);
                assert_eq!(app.status.as_deref(), Some(READ_ONLY), "{key:?}");
                assert!(app.dialog.is_none());
            }
            assert!(fs::read_to_string(dst.join("x.txt")).is_ok());
        }

        #[test]
        fn an_archive_in_a_remote_panel_keeps_the_old_way_with_a_note() {
            let (_t, mut app) = env();
            let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                crate::testutil::ok("")
            }));
            app.panels[0].location = Location::Remote(sess);
            app.panels[0].cwd = PathBuf::from("/srv");
            app.activate_file(PathBuf::from("/srv/a.zip"));
            // the old flow goes on (a text probe), the note stays on screen
            let start = Instant::now();
            while app.probe.is_some() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5), "probe timeout");
                std::thread::sleep(Duration::from_millis(2));
            }
            app.tick();
            assert!(app.panels[0].location.is_remote());
            assert!(app.panels[0].loading.is_none(), "no archive load");
            let s = app.status.clone().unwrap();
            assert!(s.contains("원격") && s.contains("로컬"), "{s}");
        }

        #[test]
        fn a_big_extraction_asks_first() {
            let (_t, mut app) = env();
            app.archive_ask_bytes = 5;
            let dst = app.panels[1].cwd.clone();
            open_zip(&mut app);
            cursor_to(&mut app, "readme.txt"); // 12 bytes
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app); // the worker planned it and asks
            // the answer to a question that may come long after the
            // confirmation defaults to "Cancel"
            assert!(
                matches!(app.dialog, Some((Dialog::Choice { selected: 1, .. }, _))),
                "{:?}",
                app.dialog
            );
            press(&mut app, KeyCode::Esc);
            wait_job(&mut app);
            assert!(app.dialog.is_none());
            assert!(!dst.join("readme.txt").exists());
            // again: a bare Enter says no
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            assert!(!dst.join("readme.txt").exists());
            // again, and agree
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            press(&mut app, KeyCode::Left);
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            assert_eq!(
                fs::read_to_string(dst.join("readme.txt")).unwrap(),
                "hello 안녕"
            );
            // a small one just runs
            app.archive_ask_bytes = 1000;
            fs::remove_file(dst.join("readme.txt")).unwrap();
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_job(&mut app);
            assert!(dst.join("readme.txt").exists());
        }

        #[test]
        fn a_finished_job_takes_its_big_question_away() {
            let (_t, mut app) = env();
            app.archive_ask_bytes = 5;
            open_zip(&mut app);
            cursor_to(&mut app, "readme.txt");
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            assert!(matches!(app.dialog, Some((_, PendingAction::ExtractLarge))));
            app.job.as_ref().unwrap().handle.cancel();
            wait_job(&mut app);
            assert!(app.dialog.is_none(), "{:?}", app.dialog);
        }

        #[test]
        fn the_viewer_of_an_archive_entry_cannot_edit_it() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            open_view(&mut app, "readme.txt");
            settle_view(&mut app);
            app.status = None;
            press(&mut app, KeyCode::F(4));
            assert_eq!(app.status.as_deref(), Some(READ_ONLY));
            assert!(app.pending_edit.is_none());
            assert!(app.viewer.is_some());
        }

        #[test]
        fn going_in_and_out_of_an_archive_leaves_cd_dash_alone() {
            let (_t, mut app) = env();
            app.prev_dirs[0] = Some(PathBuf::from("/before"));
            open_zip(&mut app);
            enter_folder(&mut app, "docs");
            press(&mut app, KeyCode::Backspace);
            settle(&mut app);
            press(&mut app, KeyCode::Backspace);
            settle(&mut app);
            assert_eq!(app.panels[0].location, Location::Local);
            assert_eq!(app.prev_dirs[0].as_deref(), Some(Path::new("/before")));
        }

        #[test]
        fn the_location_menus_local_leaves_an_archive() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            open_zip(&mut app);
            app.active = 1;
            app.switch_local(0);
            settle(&mut app);
            assert_eq!(app.panels[0].location, Location::Local);
            assert_eq!(app.panels[0].cwd, src);
            assert_eq!(app.panels[0].current().unwrap().name, "a.zip");
        }

        #[test]
        fn cd_dash_never_goes_back_into_an_archive_path() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            open_zip(&mut app);
            enter_folder(&mut app, "docs");
            let a = app.panels[0].cwd.clone();
            app.go_to_place(app.panels[1].cwd.clone());
            settle(&mut app);
            assert_ne!(app.prev_dirs[0].as_deref(), Some(a.as_path()));
            assert_eq!(app.prev_dirs[0].as_deref(), Some(src.as_path()));
        }

        #[test]
        fn the_shell_follows_the_folder_that_holds_the_archive() {
            let (_t, mut app) = env();
            let src = app.panels[0].cwd.clone();
            open_zip(&mut app);
            enter_folder(&mut app, "docs");
            app.quit(true);
            assert_eq!(app.exit_cwd(), Some(src.as_path()));
        }

        #[test]
        fn the_block_table() {
            use Action::*;
            let b = archive_block;
            assert_eq!(b(Copy, false, false), None);
            assert_eq!(b(Move, false, false), None);
            assert_eq!(b(Copy, true, false), None, "copy out is the point");
            assert_eq!(b(Move, true, false), Some(ArchiveBlock::ReadOnly));
            assert_eq!(b(Copy, false, true), Some(ArchiveBlock::ReadOnly));
            assert_eq!(b(Copy, true, true), Some(ArchiveBlock::ReadOnly));
            assert_eq!(b(Move, false, true), Some(ArchiveBlock::ReadOnly));
            assert_eq!(b(CompareDirs, false, true), Some(ArchiveBlock::Unsupported));
            assert_eq!(b(CommandLine, true, false), Some(ArchiveBlock::Unsupported));
            for ok in [
                View,
                Enter,
                Parent,
                Sort,
                Filter,
                ToggleSelect,
                SwitchPanel,
                FocusLeft,
                FocusRight,
                Quit,
            ] {
                assert_eq!(b(ok, true, false), None, "{ok:?}");
            }
        }

        #[test]
        fn copying_out_to_a_remote_panel_is_refused() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            let sess = crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                crate::testutil::ok("")
            }));
            app.panels[1].location = Location::Remote(sess);
            app.panels[1].cwd = PathBuf::from("/srv");
            cursor_to(&mut app, "readme.txt");
            press(&mut app, KeyCode::F(5));
            assert!(app.dialog.is_none());
            assert!(
                app.status.as_deref().unwrap().contains("원격"),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn leaving_an_archive_by_a_typed_path_reads_the_disk() {
            let (_t, mut app) = env();
            let dst = app.panels[1].cwd.clone();
            open_zip(&mut app);
            app.go_to_place(dst.clone());
            settle(&mut app);
            assert_eq!(app.panels[0].location, Location::Local);
            assert_eq!(app.panels[0].cwd, dst);
        }

        #[test]
        fn the_panel_draws_the_archive_listing() {
            let (_t, mut app) = env();
            open_zip(&mut app);
            let rows = draw_app(&mut app, 100, 12).join("\n");
            assert!(rows.contains("docs"), "{rows}");
            assert!(rows.contains("readme"), "{rows}");
            assert!(rows.contains("12B"), "{rows}");
        }

        #[test]
        fn quick_view_extracts_only_what_the_preview_shows() {
            let (_t, mut app) = env();
            let big = app.panels[0].cwd.join("big.zip");
            {
                let mut w = zip::ZipWriter::new(fs::File::create(&big).unwrap());
                let o = zip::write::SimpleFileOptions::default();
                w.start_file("big.txt", o).unwrap();
                w.write_all(&vec![b'x'; 300_000]).unwrap();
                w.finish().unwrap();
            }
            app.active_panel_mut().reload();
            let sizes = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::clone(&sizes);
            app.preview_runner = Arc::new(move |p: &Path| {
                log.lock().unwrap().push(fs::metadata(p).unwrap().len());
                Preview::Empty
            });
            app.preview_debounce = Duration::ZERO;
            cursor_to(&mut app, "big.zip");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            cursor_to(&mut app, "big.txt");
            press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            settle_preview(&mut app);
            let limit = preview::Limits::PREVIEW.max_bytes as u64;
            assert_eq!(*sizes.lock().unwrap(), vec![limit + 4]);
        }

        /// A zip next to `a.zip` with one entry; the panel is reloaded.
        fn add_zip(app: &mut App, zip_name: &str, entry: &str, body: &[u8]) {
            let path = app.panels[0].cwd.join(zip_name);
            let mut w = zip::ZipWriter::new(fs::File::create(path).unwrap());
            let o = zip::write::SimpleFileOptions::default();
            w.start_file(entry, o).unwrap();
            w.write_all(body).unwrap();
            w.finish().unwrap();
            app.active_panel_mut().reload();
        }

        #[test]
        fn a_big_binary_entry_shows_its_real_size_not_the_cut_copy() {
            let (_t, mut app) = env();
            app.preview_debounce = Duration::ZERO;
            let mut body = vec![0u8; 200_000];
            body[0] = 0x7f;
            add_zip(&mut app, "bin.zip", "data.bin", &body);
            cursor_to(&mut app, "bin.zip");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            cursor_to(&mut app, "data.bin");
            press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            settle_preview(&mut app);
            match app.preview_shown() {
                Some(Preview::Binary { size, .. }) => assert_eq!(*size, 200_000),
                other => panic!("{other:?}"),
            }
            // the viewer's loader (cut at its own limit) is fixed up the same way
            let sess = app.panels[0].location.archive().cloned().unwrap();
            let loader: ViewerLoader = Arc::new(preview::preview_path);
            let never = std::sync::atomic::AtomicBool::new(false);
            let p = archive_entry_preview(&sess, &[], "data.bin", &loader, 1000, &never);
            assert!(matches!(p, Preview::Binary { size: 200_000, .. }), "{p:?}");
        }

        #[test]
        fn the_cut_marker_survives_a_four_byte_char_at_the_limit() {
            let (_t, mut app) = env();
            app.preview_debounce = Duration::ZERO;
            let limit = preview::Limits::PREVIEW.max_bytes;
            let mut body = "a".repeat(limit - 1).into_bytes();
            body.extend("😀".as_bytes()); // bytes limit-1 .. limit+3
            body.extend(b"more");
            add_zip(&mut app, "emoji.zip", "t.txt", &body);
            cursor_to(&mut app, "emoji.zip");
            press(&mut app, KeyCode::Enter);
            settle(&mut app);
            cursor_to(&mut app, "t.txt");
            press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            settle_preview(&mut app);
            match app.preview_shown() {
                Some(Preview::Text { truncated, .. }) => assert!(*truncated),
                other => panic!("{other:?}"),
            }
        }

        #[test]
        fn moving_on_cancels_the_archive_preview_in_flight() {
            let (_t, mut app) = env();
            app.preview_debounce = Duration::ZERO;
            let gate = Arc::new(Mutex::new(()));
            let started = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (g, st) = (Arc::clone(&gate), Arc::clone(&started));
            app.preview_runner = Arc::new(move |_p: &Path| {
                st.store(true, std::sync::atomic::Ordering::SeqCst);
                let _wait = g.lock().unwrap();
                Preview::Info("first".into())
            });
            open_zip(&mut app);
            cursor_to(&mut app, "readme.txt");
            let held = gate.lock().unwrap();
            press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            let start = Instant::now();
            while !started.load(std::sync::atomic::Ordering::SeqCst) {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5), "never started");
                std::thread::sleep(Duration::from_millis(2));
            }
            let flag = app.preview_cancel_flag();
            assert!(!flag.load(std::sync::atomic::Ordering::SeqCst));
            cursor_to(&mut app, "docs");
            app.tick();
            assert!(
                flag.load(std::sync::atomic::Ordering::SeqCst),
                "told to stop"
            );
            drop(held);
            settle_preview(&mut app);
            assert_eq!(
                app.preview_shown(),
                Some(&Preview::Info("압축 파일 안의 폴더".into())),
                "the new target is not stuck behind the old one"
            );
        }

        #[test]
        fn quick_view_previews_archive_entries() {
            let (_t, mut app) = env();
            app.preview_debounce = Duration::ZERO;
            open_zip(&mut app);
            cursor_to(&mut app, "readme.txt");
            press_mods(&mut app, KeyCode::Char('q'), KeyModifiers::CONTROL);
            app.tick();
            assert!(app.preview_pending(), "extracted on a worker");
            settle_preview(&mut app);
            let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
            assert!(rows.contains("미리보기:readme.txt"), "{rows}");
            assert!(rows.contains("hello안녕"), "{rows}");
            // a folder in the archive is only named, nothing is extracted
            cursor_to(&mut app, "docs");
            settle_preview(&mut app);
            let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
            assert!(rows.contains("압축파일안의폴더"), "{rows}");
            // the archive panel is untouched
            assert!(app.panels[0].location.is_archive());
            assert_eq!(names(&app), vec!["..", "docs", "readme.txt"]);
            // an entry whose name has spaces and a quote
            enter_folder(&mut app, "docs");
            enter_folder(&mut app, "sub dir");
            cursor_to(&mut app, "it's.txt");
            settle_preview(&mut app);
            let rows = draw_app(&mut app, 100, 14).join("\n").replace(' ', "");
            assert!(rows.contains("quote"), "{rows}");
        }
    }

    // ---- HDIR-174: the job queue ----

    mod queue {
        use super::*;
        use crate::tasks::State;

        fn focus(app: &mut App, name: &str) {
            let i = app.panels[0]
                .entries
                .iter()
                .position(|e| e.name == name)
                .unwrap_or_else(|| panic!("{name} not listed"));
            app.panels[0].cursor = i;
        }

        /// F5 / F6 on `name`, accept the default target.
        fn confirm(app: &mut App, key: KeyCode, name: &str) {
            focus(app, name);
            press(app, key);
            press(app, KeyCode::Enter);
        }

        /// Job 1: a copy of a.txt held at its overwrite question (the
        /// question is dismissed without an answer, so the worker waits).
        fn hold_first(app: &mut App, tmp: &TempDir) {
            start_conflict(app, tmp);
            app.dialog = None;
            assert!(app.job.is_some());
        }

        /// Let job 1 go on: skip the held file.
        fn release(app: &mut App) {
            app.job
                .as_ref()
                .expect("a running job")
                .handle
                .answer(ConflictAnswer::Skip);
        }

        fn state_of(app: &App, id: JobId) -> State {
            app.queue.get(id).expect("listed").state
        }

        fn note_of(app: &App, id: JobId) -> String {
            app.queue
                .get(id)
                .and_then(|j| j.note.clone())
                .unwrap_or_default()
        }

        #[test]
        fn a_second_copy_waits_in_line_and_runs_after_the_first() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            let status = app.status.clone().unwrap();
            assert!(status.starts_with("대기열에 넣음: 복사"), "{status}");
            assert!(status.contains("대기 1번째"), "{status}");
            assert_eq!(app.queue.waiting(), 1);
            assert!(app.dialog.is_none(), "no prompt, no refusal");
            assert!(!tmp.path().join("dst/b.txt").exists(), "waits its turn");
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "B"
            );
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "OLD",
                "skipped as answered"
            );
            assert_eq!(state_of(&app, 1), State::Partial, "a.txt was skipped");
            assert_eq!(state_of(&app, 2), State::Done);
        }

        #[test]
        fn three_jobs_run_one_at_a_time_in_the_order_confirmed() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            app.panels[0].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "c.txt");
            confirm(&mut app, KeyCode::F(5), "b.txt");
            release(&mut app);
            let start = Instant::now();
            while app.job.is_some() {
                app.tick();
                // the line and the worker agree on who runs: never two at once
                if let Some(j) = app.job.as_ref() {
                    assert_eq!(app.queue.running().map(|r| r.id), Some(j.id));
                }
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            // c.txt (job 2) finished before b.txt (job 3)
            let order: Vec<JobId> = app.queue.rows().iter().map(|j| j.id).collect();
            assert_eq!(order, vec![3, 2, 1], "finished, newest first");
        }

        #[test]
        fn a_queued_job_uses_the_paths_confirmed_not_the_panels_now() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            // the user leaves both folders meanwhile
            let elsewhere = tmp.path().join("elsewhere");
            fs::create_dir(&elsewhere).unwrap();
            app.panels[0] = Panel::new(elsewhere.clone());
            app.panels[1] = Panel::new(elsewhere);
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "B"
            );
        }

        #[test]
        fn a_source_that_became_a_folder_while_waiting_is_left_alone() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(6), "b.txt");
            let b = tmp.path().join("src/b.txt");
            fs::remove_file(&b).unwrap();
            fs::create_dir(&b).unwrap();
            fs::write(b.join("inner.txt"), "precious").unwrap();
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(fs::read_to_string(b.join("inner.txt")).unwrap(), "precious");
            assert!(!tmp.path().join("dst/b.txt").exists(), "never moved");
            assert_eq!(state_of(&app, 2), State::Failed);
            let note = note_of(&app, 2);
            assert!(
                note.contains("바뀌어서 건너뜀") && note.contains("파일 → 폴더"),
                "{note}"
            );
            assert_eq!(app.undo.len(), 0, "nothing moved, nothing to undo");
        }

        #[test]
        fn a_source_gone_while_waiting_fails_clearly_and_the_line_goes_on() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            app.panels[0].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(6), "b.txt");
            confirm(&mut app, KeyCode::F(5), "c.txt");
            fs::remove_file(tmp.path().join("src/b.txt")).unwrap();
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 2), State::Failed);
            assert!(
                note_of(&app, 2).contains("없어져서 건너뜀"),
                "{}",
                note_of(&app, 2)
            );
            assert_eq!(
                state_of(&app, 3),
                State::Done,
                "a failure does not stop the line"
            );
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/c.txt")).unwrap(),
                "C"
            );
        }

        #[test]
        fn a_job_that_never_waited_is_not_second_guessed() {
            // the listing is stale (b.txt is a folder now) but the user just
            // confirmed it: today's behaviour, no extra check
            let (tmp, mut app) = fixture_job();
            let b = tmp.path().join("src/b.txt");
            fs::remove_file(&b).unwrap();
            fs::create_dir(&b).unwrap();
            confirm(&mut app, KeyCode::F(6), "b.txt");
            wait_idle(&mut app);
            assert!(tmp.path().join("dst/b.txt").is_dir());
        }

        fn app_with_dir_and_fake_trash() -> (TempDir, App, Fake) {
            let tmp = tempfile::tempdir().unwrap();
            let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
            fs::create_dir_all(src.join("d")).unwrap();
            fs::create_dir(&dst).unwrap();
            fs::write(src.join("d/inner.txt"), "I").unwrap();
            fs::write(src.join("a.txt"), "A").unwrap();
            fs::write(dst.join("a.txt"), "OLD").unwrap();
            let fake: Fake = Arc::new(FakeTrash::new());
            let app = App::with_trash(src, dst, fake.clone());
            (tmp, app, fake)
        }

        /// Job 1: copy a.txt over the one in dst, held at the question.
        fn hold_a_txt(app: &mut App) {
            app.panels[1].reload();
            confirm(app, KeyCode::F(5), "a.txt");
            wait_dialog(app);
            app.dialog = None;
        }

        #[test]
        fn deleting_a_folder_before_a_queued_copy_of_it_gives_the_same_result_as_by_hand() {
            let (tmp, mut app, _fake) = app_with_dir_and_fake_trash();
            hold_a_txt(&mut app);
            // job 2: delete d; job 3: copy d (queued after the delete)
            focus(&mut app, "d");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            confirm(&mut app, KeyCode::F(5), "d");
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 2), State::Done);
            assert!(!tmp.path().join("src/d").exists(), "deleted first");
            assert_eq!(state_of(&app, 3), State::Failed);
            let note = note_of(&app, 3);
            assert!(
                note.contains("없어져서 건너뜀") && note.contains("d"),
                "{note}"
            );
            assert!(!tmp.path().join("dst/d").exists());
        }

        #[test]
        fn a_queued_delete_leaves_alone_what_changed_and_trashes_the_rest() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            let src = tmp.path().join("src");
            for n in ["b.txt", "c.txt", "e.txt"] {
                fs::write(src.join(n), n).unwrap();
            }
            app.panels[0].reload();
            hold_a_txt(&mut app);
            for n in ["b.txt", "c.txt", "e.txt"] {
                focus(&mut app, n);
                press(&mut app, KeyCode::Char(' '));
            }
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.queue.waiting(), 1);
            // b.txt turns into a folder, c.txt disappears
            fs::remove_file(src.join("b.txt")).unwrap();
            fs::create_dir(src.join("b.txt")).unwrap();
            fs::remove_file(src.join("c.txt")).unwrap();
            release(&mut app);
            wait_idle(&mut app);
            assert!(src.join("b.txt").is_dir(), "the folder is not trashed");
            assert!(!src.join("e.txt").exists(), "e.txt was trashed");
            assert_eq!(fake.trashed.lock().unwrap().len(), 1);
            let status = app.status.clone().unwrap();
            assert!(status.contains("휴지통: 1개, 실패 2개"), "{status}");
            assert_eq!(state_of(&app, 2), State::Failed);
        }

        #[test]
        fn a_delete_is_held_when_the_copy_before_it_was_cancelled() {
            let (tmp, mut app, _fake) = app_with_dir_and_fake_trash();
            hold_a_txt(&mut app); // copies a.txt, held at the question
            focus(&mut app, "a.txt");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter); // delete a.txt: waits
            assert_eq!(app.queue.waiting(), 1);
            press(&mut app, KeyCode::Esc); // cancel the copy
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 1), State::Cancelled);
            assert_eq!(state_of(&app, 2), State::Cancelled, "the delete is held");
            assert!(
                note_of(&app, 2).contains("앞 작업(#1)이 온전히 끝나지 않아"),
                "{}",
                note_of(&app, 2)
            );
            assert!(tmp.path().join("src/a.txt").exists(), "the file is safe");
            assert!(
                app.status
                    .as_deref()
                    .unwrap()
                    .contains("기다리던 작업 1개는"),
                "{:?}",
                app.status
            );
        }

        #[test]
        fn overwrite_all_does_not_leak_into_the_next_job() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
            app.panels[1].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            app.job
                .as_ref()
                .unwrap()
                .handle
                .answer(ConflictAnswer::OverwriteAll);
            wait_question(&mut app); // job 2 asks for itself
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Choice { message, .. } => {
                    assert!(message[0].contains("b.txt"), "{message:?}");
                    assert!(message[1].starts_with("작업 #2:"), "{message:?}");
                }
                d => panic!("{d:?}"),
            }
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "A"
            );
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "OLDB",
                "not overwritten without being asked"
            );
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "OLDB"
            );
        }

        /// Job 1 asks about a.txt while the user is in the command line:
        /// the question waits and the typed keys stay in the command line.
        #[test]
        fn a_question_waits_for_the_command_line_and_does_not_take_its_keys() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
            app.panels[1].reload();
            focus(&mut app, "a.txt");
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Char(':'));
            let start = Instant::now();
            while app.pending_conflict.is_none() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            app.tick();
            assert!(app.dialog.is_none(), "the prompt is not interrupted");
            for c in "os".chars() {
                press(&mut app, KeyCode::Char(c));
            }
            assert_eq!(app.cmdline.as_ref().unwrap().value, "os");
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "OLD"
            );
            press(&mut app, KeyCode::Esc);
            app.tick();
            assert!(app.dialog.is_none(), "not over a plain panel by itself");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Enter);
            assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
            press(&mut app, KeyCode::Enter); // the default is Skip
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "OLD"
            );
        }

        #[test]
        fn a_question_waits_while_a_menu_or_a_page_is_open() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
            app.panels[1].reload();
            focus(&mut app, "a.txt");
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::F(9));
            let start = Instant::now();
            while app.pending_conflict.is_none() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            app.tick();
            assert!(app.dialog.is_none() && app.menu.is_some());
            press(&mut app, KeyCode::Esc);
            app.tick();
            assert!(app.dialog.is_none(), "not over a plain panel by itself");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_some());
            press(&mut app, KeyCode::Esc); // cancels the job
            wait_idle(&mut app);
        }

        #[test]
        fn undo_is_refused_while_jobs_wait_and_each_job_leaves_one_entry_after() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            app.panels[0].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(6), "b.txt");
            confirm(&mut app, KeyCode::F(6), "c.txt");
            app.undo.push(UndoOp::Mkdir {
                path: tmp.path().join("nothing"),
            });
            ctrl_z(&mut app);
            assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
            assert_eq!(app.undo.len(), 1, "nothing popped");
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(app.undo.len(), 3, "mkdir + one entry per finished move");
            ctrl_z(&mut app);
            wait_idle(&mut app);
            assert!(
                tmp.path().join("src/c.txt").exists(),
                "the last job is undone first"
            );
            assert!(!tmp.path().join("src/b.txt").exists());
        }

        #[test]
        fn quit_with_jobs_asks_says_how_many_and_drops_the_waiting_ones() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            press(&mut app, KeyCode::F(10));
            assert!(app.running, "asks first");
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Confirm { message, .. } => {
                    assert!(message[0].contains("실행 중 1개, 대기 1개"), "{message:?}");
                    assert!(
                        message[1].contains("대기 중인 작업은 버립니다"),
                        "{message:?}"
                    );
                }
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Esc);
            assert!(
                app.running && app.queue.waiting() == 1,
                "Esc keeps everything"
            );
            press(&mut app, KeyCode::F(10));
            press(&mut app, KeyCode::Enter);
            assert!(!app.running);
            assert_eq!(app.queue.waiting(), 0);
            assert!(
                app.finish_jobs(Duration::from_secs(5)),
                "the running job stopped"
            );
            assert!(
                !tmp.path().join("dst/b.txt").exists(),
                "the waiting one never ran"
            );
        }

        #[test]
        fn quit_without_jobs_does_not_ask() {
            let (_t, mut app) = fixture_job();
            press(&mut app, KeyCode::F(10));
            assert!(!app.running && app.dialog.is_none());
        }

        #[test]
        fn the_list_cancels_one_waiting_job_without_touching_the_others() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            app.panels[0].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            confirm(&mut app, KeyCode::F(5), "c.txt");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            assert!(app.job_list.is_some());
            press(&mut app, KeyCode::Down); // job 2 (b.txt)
            press(&mut app, KeyCode::Delete);
            assert_eq!(state_of(&app, 2), State::Cancelled);
            assert_eq!(
                app.queue.running().unwrap().id,
                1,
                "the running job goes on"
            );
            press(&mut app, KeyCode::Esc);
            assert!(app.job_list.is_none());
            release(&mut app);
            wait_idle(&mut app);
            assert!(!tmp.path().join("dst/b.txt").exists());
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/c.txt")).unwrap(),
                "C"
            );
        }

        #[test]
        fn the_list_cancels_the_running_job_and_the_next_one_starts() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Delete); // row 0 = the running job
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 1), State::Cancelled);
            assert_eq!(state_of(&app, 2), State::Done);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "B"
            );
        }

        #[test]
        fn a_move_queued_behind_a_copy_of_the_same_file_gives_the_by_hand_result() {
            let (tmp, mut app) = fixture_job();
            let dst2 = tmp.path().join("dst2");
            fs::create_dir(&dst2).unwrap();
            hold_first(&mut app, &tmp); // job 1: copy a.txt over dst/a.txt
            focus(&mut app, "a.txt");
            press(&mut app, KeyCode::F(6));
            if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
                *value = dst2.to_string_lossy().into_owned();
                *cursor = value.chars().count();
            }
            press(&mut app, KeyCode::Enter); // job 2: move a.txt to dst2
            assert_eq!(app.queue.waiting(), 1);
            app.job
                .as_ref()
                .unwrap()
                .handle
                .answer(ConflictAnswer::Overwrite);
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "A"
            );
            assert_eq!(fs::read_to_string(dst2.join("a.txt")).unwrap(), "A");
            assert!(
                !tmp.path().join("src/a.txt").exists(),
                "moved after the copy"
            );
            assert_eq!(
                (state_of(&app, 1), state_of(&app, 2)),
                (State::Done, State::Done)
            );
            assert_eq!(app.undo.len(), 1, "only the move can be undone");
        }

        #[test]
        fn the_list_cursor_stays_on_its_job_when_rows_move() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
            app.panels[0].reload();
            app.panels[1].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt"); // job 2 asks too
            confirm(&mut app, KeyCode::F(5), "c.txt"); // job 3
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Down); // on job 3
            release(&mut app); // job 1 ends: the rows reorder, job 2 asks
            let start = Instant::now();
            while !app.queue.running().is_some_and(|j| j.id == 2 && j.asking) {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            assert!(app.dialog.is_none(), "the open list is not interrupted");
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("질문 대기"), "{text}");
            press(&mut app, KeyCode::Delete);
            assert_eq!(
                state_of(&app, 3),
                State::Cancelled,
                "the job under the cursor"
            );
            assert_eq!(state_of(&app, 2), State::Running);
            let said = app.status.clone().unwrap();
            assert!(said.contains("대기 작업을 취소함"), "{said}");
            press(&mut app, KeyCode::Esc);
            app.tick();
            assert!(app.dialog.is_none(), "not asked over the panel by itself");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_some(), "asked when the user opens it");
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
            assert!(!tmp.path().join("dst/c.txt").exists());
        }

        #[test]
        fn cancelling_a_running_delete_from_the_list_says_it_cannot_be() {
            let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(src.join("f.txt"), "x").unwrap();
            let fake = Arc::new(FakeTrash::new());
            *fake.gate.lock().unwrap() = Some(Arc::clone(&released));
            let mut app = App::with_trash(src.clone(), src, fake);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            assert!(app.task.is_some());
            // quitting says a running delete is not stopped
            press(&mut app, KeyCode::F(10));
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Confirm { message, .. } => {
                    assert!(
                        message
                            .iter()
                            .any(|m| m.contains("삭제는 중간에 멈출 수 없어")),
                        "{message:?}"
                    );
                }
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Esc);
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Delete);
            assert_eq!(
                app.status.as_deref(),
                Some("삭제는 시작된 뒤에는 취소할 수 없음")
            );
            assert_eq!(app.queue.running().unwrap().state, State::Running);
            released.store(true, std::sync::atomic::Ordering::SeqCst);
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
        }

        #[test]
        fn failed_jobs_stay_in_the_list_until_it_is_dismissed() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(6), "b.txt");
            fs::remove_file(tmp.path().join("src/b.txt")).unwrap();
            release(&mut app);
            wait_idle(&mut app);
            assert!(app.queue.has_problem());
            assert_eq!(
                app.with_queue_note("x".into()),
                "x · 문제 2",
                "the skip counts too"
            );
            // the running line says so while jobs go on; the list shows it
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Char('j')); // not a list key: ignored
            assert!(app.job_list.is_some());
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("#2") && text.contains("실패"), "{text}");
            press(&mut app, KeyCode::Esc);
            assert!(!app.queue.has_finished(), "dismissed with the list");
        }

        #[test]
        fn the_status_line_shows_progress_how_many_wait_and_problems() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            confirm(&mut app, KeyCode::F(5), "b.txt");
            let line = app.job.as_ref().unwrap().view.status_line();
            assert_eq!(
                app.with_queue_note(line.clone()),
                format!("{line} · 대기 2")
            );
            crate::i18n::with_lang(crate::i18n::Lang::En, || {
                assert_eq!(
                    app.with_queue_note("Copying 0/1".into()),
                    "Copying 0/1 · 2 waiting"
                );
            });
            // 80 columns: the whole line fits on the status row
            app.status =
                Some(app.with_queue_note("복사 중 3/10 · 45% · 한글 파일 이름.txt".into()));
            let text = draw_text(&mut app, 80, 24);
            let row = text
                .lines()
                .find(|l| l.contains("복사 중 3/10"))
                .expect("status row");
            assert!(row.contains("· 대기 2"), "{row}");
            assert!(
                unicode_width::UnicodeWidthStr::width(row.trim_end()) <= 80,
                "{row}"
            );
        }

        #[test]
        fn selection_is_cleared_for_the_queued_sources_only() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            app.panels[0].reload();
            hold_first(&mut app, &tmp);
            // select b.txt, queue its copy; then select c.txt (not queued)
            focus(&mut app, "b.txt");
            press(&mut app, KeyCode::Char(' '));
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            focus(&mut app, "c.txt");
            press(&mut app, KeyCode::Char(' '));
            let cursor = app.panels[0].cursor;
            release(&mut app);
            wait_idle(&mut app);
            // b.txt was copied (and unselected); c.txt stays selected
            let sel = &app.panels[0].selected;
            assert!(
                !sel.contains(OsStr::new("b.txt")) && sel.contains(OsStr::new("c.txt")),
                "{sel:?}"
            );
            assert_eq!(app.panels[0].cursor, cursor, "the cursor stays");
        }

        #[test]
        fn mkdir_rename_and_config_are_still_refused_while_jobs_wait() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            press(&mut app, KeyCode::F(7));
            type_str(&mut app, "nope");
            press(&mut app, KeyCode::Enter);
            assert_eq!(app.status.as_deref(), Some("작업 진행 중"));
            assert!(!tmp.path().join("src/nope").exists());
            press(&mut app, KeyCode::Esc); // cancel the held copy
            wait_idle(&mut app);
        }

        #[test]
        fn the_line_has_a_limit_and_says_so() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            for _ in 0..tasks::WAITING_CAP {
                confirm(&mut app, KeyCode::F(5), "b.txt");
            }
            assert_eq!(app.queue.waiting(), tasks::WAITING_CAP);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            assert!(
                app.status.as_deref().unwrap().contains("가득"),
                "{:?}",
                app.status
            );
            assert_eq!(app.queue.waiting(), tasks::WAITING_CAP);
            press(&mut app, KeyCode::Esc);
            app.queue.drop_waiting();
            wait_idle(&mut app);
        }

        // ---- review round: data-loss sequences ----

        use std::cell::Cell;

        thread_local! {
            static NOW_MS: Cell<u64> = const { Cell::new(1_000_000) };
        }

        fn advance(ms: u64) {
            NOW_MS.with(|n| n.set(n.get() + ms));
        }

        fn fake_mono() -> Instant {
            static BASE: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            *BASE.get_or_init(Instant::now) + Duration::from_millis(NOW_MS.with(Cell::get))
        }

        /// Wait until a job's question is waiting, then open it the way a
        /// user does: Alt+J (a no-op when it opened by itself).
        fn open_question(app: &mut App) {
            let start = Instant::now();
            while app.dialog.is_none()
                && app.pending_conflict.is_none()
                && app.pending_large.is_none()
            {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5), "no question came");
            }
            if app.dialog.is_none() {
                press_mods(app, KeyCode::Char('j'), KeyModifiers::ALT);
                press(app, KeyCode::Enter); // on the asking job's row
                app.tick();
            }
            assert!(app.dialog.is_some(), "the question did not open");
        }

        fn wait_pending_question(app: &mut App) {
            let start = Instant::now();
            while app.pending_conflict.is_none() && app.dialog.is_none() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5), "no question came");
            }
        }

        fn select_names(app: &mut App, names: &[&str]) {
            for n in names {
                focus(app, n);
                press(app, KeyCode::Char(' '));
            }
        }

        fn with_dst_dir_d(app: &mut App, tmp: &TempDir, inner: Option<&str>) {
            let d = tmp.path().join("dst/d");
            fs::create_dir(&d).unwrap();
            if let Some(text) = inner {
                fs::write(d.join("inner.txt"), text).unwrap();
            }
            app.panels[1].reload();
        }

        // H1: a delete is held behind any job that left a source undone

        #[test]
        fn one_skip_on_a_newer_file_holds_the_delete_of_the_source_folder() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            with_dst_dir_d(&mut app, &tmp, Some("NEWER"));
            hold_a_txt(&mut app);
            confirm(&mut app, KeyCode::F(5), "d"); // job 2 asks about inner.txt
            focus(&mut app, "d");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter); // job 3
            release(&mut app);
            open_question(&mut app);
            press(&mut app, KeyCode::Char('s')); // Skip
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 2), State::Partial);
            assert_eq!(state_of(&app, 3), State::Cancelled);
            assert!(tmp.path().join("src/d/inner.txt").exists());
            assert!(fake.trashed.lock().unwrap().is_empty());
        }

        #[test]
        fn a_clean_copy_does_not_hold_the_delete_that_follows_it() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            hold_a_txt(&mut app);
            confirm(&mut app, KeyCode::F(5), "d");
            focus(&mut app, "d");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 2), State::Done);
            assert_eq!(state_of(&app, 3), State::Done);
            assert!(tmp.path().join("dst/d/inner.txt").exists());
            assert_eq!(fake.trashed.lock().unwrap().len(), 1);
        }

        fn report(outcome: OpOutcome) -> OpReport {
            OpReport {
                outcome,
                ..OpReport::failed("")
            }
        }

        fn ends(exact: bool, paths: &[&str], r: &OpReport) -> (State, Vec<PathBuf>) {
            let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
            let e = ending(exact, &paths, r);
            (e.state, e.hold)
        }

        #[test]
        fn how_a_job_ends_decides_what_it_holds() {
            let all = vec![PathBuf::from("/s/a"), PathBuf::from("/s/b")];
            // clean: nothing held
            let mut r = report(OpOutcome::Done);
            r.done_sources = all.clone();
            assert_eq!(ends(true, &["/s/a", "/s/b"], &r), (State::Done, vec![]));
            // a source not in done_sources (a FIFO, a special file)
            r.done_sources = vec![PathBuf::from("/s/a")];
            assert_eq!(
                ends(true, &["/s/a", "/s/b"], &r),
                (State::Partial, vec![PathBuf::from("/s/b")])
            );
            // anything skipped, partial or changed: every overlap is held
            for set in [
                |r: &mut OpReport| r.skipped = 1,
                |r: &mut OpReport| r.partial = 1,
                |r: &mut OpReport| r.changed = 1,
            ] {
                let mut r = report(OpOutcome::Done);
                r.done_sources = all.clone();
                set(&mut r);
                assert_eq!(
                    ends(true, &["/s/a", "/s/b"], &r),
                    (State::Partial, all.clone())
                );
            }
            // an extraction names the archive; refused entries are skipped ones
            let mut r = report(OpOutcome::Done);
            r.skipped = 2;
            assert_eq!(
                ends(false, &["/s/z.zip"], &r),
                (State::Partial, vec![PathBuf::from("/s/z.zip")])
            );
            let clean = report(OpOutcome::Done);
            assert_eq!(ends(false, &["/s/z.zip"], &clean), (State::Done, vec![]));
            // failed and cancelled hold everything
            for o in [OpOutcome::Cancelled, OpOutcome::Failed("x".into())] {
                let r = report(o);
                assert_eq!(ends(true, &["/s/a"], &r).1, vec![PathBuf::from("/s/a")]);
            }
        }

        // H2: a question never opens by itself over a plain panel

        #[test]
        fn a_question_waits_while_the_properties_popup_is_open() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
            app.panels[1].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            release(&mut app);
            wait_pending_question(&mut app);
            press_mods(&mut app, KeyCode::Char('i'), KeyModifiers::ALT);
            assert!(app.props.open.is_some());
            app.ask_fresh = app.job.as_ref().map(|j| j.id);
            app.tick();
            assert!(app.dialog.is_none(), "opened over the popup");
            press(&mut app, KeyCode::Esc);
            assert!(app.props.open.is_none());
            app.ask_fresh = app.job.as_ref().map(|j| j.id);
            app.tick();
            assert!(app.dialog.is_some(), "asked once the popup is closed");
        }

        #[test]
        fn a_question_that_comes_later_waits_for_alt_j_and_stray_keys_do_nothing() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
            app.panels[1].reload();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            release(&mut app);
            wait_pending_question(&mut app); // job 2 asks about b.txt
            app.tick();
            assert!(app.dialog.is_none(), "not opened over the panel");
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("작업 #2") && text.contains("Alt+J"), "{text}");
            // keys that would answer it do nothing to it
            for (code, mods) in [
                (KeyCode::Tab, KeyModifiers::NONE),
                (KeyCode::Right, KeyModifiers::NONE),
                (KeyCode::Enter, KeyModifiers::NONE),
                (KeyCode::Char('o'), KeyModifiers::NONE),
                (KeyCode::Char('o'), KeyModifiers::CONTROL),
                // (Esc is left out: on a plain panel it stops the running job)
            ] {
                press_mods(&mut app, code, mods);
                app.tick();
            }
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "OLDB"
            );
            // progress messages do not erase the notice
            app.status = Some("복사 중 1/1".into());
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("작업 #2") && text.contains("Alt+J"), "{text}");
            // Alt+J lists the jobs; Enter on the asking one opens its question
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            assert!(app.dialog.is_none() && app.job_list.is_some());
            press(&mut app, KeyCode::Enter);
            match &app.dialog.as_ref().expect("opened by Alt+J").0 {
                Dialog::Choice { message, .. } => {
                    assert!(message[1].starts_with("작업 #2:"), "{message:?}")
                }
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "OLDB"
            );
        }

        #[test]
        fn a_question_right_after_confirming_opens_at_once_and_ignores_keys_in_flight() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
            app.panels[1].reload();
            app.mono = fake_mono;
            app.ask_guard = Duration::from_millis(300);
            confirm(&mut app, KeyCode::F(5), "a.txt");
            wait_dialog(&mut app);
            // the user's next keys were already on their way
            for code in [KeyCode::Right, KeyCode::Enter, KeyCode::Char('o')] {
                press(&mut app, code);
            }
            assert!(app.dialog.is_some(), "still asking");
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "OLD"
            );
            advance(301);
            press(&mut app, KeyCode::Char('o'));
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "A"
            );
        }

        #[test]
        fn a_second_question_of_the_same_job_opens_while_the_user_answers() {
            let (tmp, mut app) = fixture_job();
            for n in ["a.txt", "b.txt"] {
                fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
            }
            app.panels[1].reload();
            select_names(&mut app, &["a.txt", "b.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            press(&mut app, KeyCode::Char('s'));
            let start = Instant::now();
            while app.job.is_some() && app.dialog.is_none() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            assert!(app.dialog.is_some(), "the next conflict follows the answer");
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
        }

        #[test]
        fn control_and_alt_letters_do_not_answer_a_choice() {
            let (tmp, mut app) = fixture_job();
            start_conflict(&mut app, &tmp);
            press_mods(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
            // not an answer: the question goes back to waiting
            assert!(app.dialog.is_none() && app.pending_conflict.is_some());
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Enter);
            press_mods(&mut app, KeyCode::Char('o'), KeyModifiers::ALT);
            assert!(app.dialog.is_none() && app.pending_conflict.is_some());
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_some());
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap(),
                "OLD"
            );
        }

        // M1: the selection moves with the job

        #[test]
        fn the_selection_of_queued_items_is_cleared_when_the_job_is_confirmed() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            select_names(&mut app, &["b.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            assert!(
                app.panels[0].selected.is_empty(),
                "{:?}",
                app.panels[0].selected
            );
            assert_eq!(app.queue.waiting(), 1);
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
        }

        fn confirm_to(app: &mut App, key: KeyCode, target: &str) {
            press(app, key);
            if let Some((Dialog::Input { value, cursor, .. }, _)) = app.dialog.as_mut() {
                *value = target.to_string();
                *cursor = value.chars().count();
            }
            press(app, KeyCode::Enter);
        }

        #[test]
        fn items_come_back_selected_when_their_job_fails() {
            let (_tmp, mut app) = fixture_job();
            select_names(&mut app, &["a.txt", "b.txt"]);
            confirm_to(&mut app, KeyCode::F(5), "no-such-folder");
            assert!(app.panels[0].selected.is_empty(), "cleared at confirmation");
            wait_idle(&mut app);
            let sel = &app.panels[0].selected;
            assert!(
                sel.contains(OsStr::new("a.txt")) && sel.contains(OsStr::new("b.txt")),
                "{sel:?}"
            );
        }

        #[test]
        fn they_do_not_come_back_over_a_newer_selection() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            app.panels[0].reload();
            hold_first(&mut app, &tmp);
            select_names(&mut app, &["b.txt"]);
            confirm_to(&mut app, KeyCode::F(5), "no-such-folder");
            select_names(&mut app, &["c.txt"]); // something else, meanwhile
            release(&mut app);
            wait_idle(&mut app);
            let sel = &app.panels[0].selected;
            assert!(
                sel.contains(OsStr::new("c.txt")) && !sel.contains(OsStr::new("b.txt")),
                "{sel:?}"
            );
        }

        #[test]
        fn a_cancelled_waiting_job_gives_its_selection_back() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            select_names(&mut app, &["b.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::Delete);
            assert!(app.panels[0].selected.contains(OsStr::new("b.txt")));
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
        }

        // M2: a delete confirmed after an overlapping job went wrong

        #[test]
        fn a_delete_confirmed_after_a_failed_copy_of_it_asks_again() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            focus(&mut app, "a.txt");
            confirm_to(&mut app, KeyCode::F(5), "no-such-folder"); // copy a.txt: fails
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 1), State::Failed);
            focus(&mut app, "a.txt");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            match &app.dialog.as_ref().expect("asks again").0 {
                Dialog::Choice {
                    message, selected, ..
                } => {
                    assert!(message.iter().any(|m| m.contains("#1")), "{message:?}");
                    assert_eq!(*selected, 0, "the default is Cancel");
                }
                d => panic!("{d:?}"),
            }
            // a double Enter on F8 does not pass both questions
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_none() && app.queue.active() == 0);
            assert!(fake.trashed.lock().unwrap().is_empty());
            assert!(fake.trashed.lock().unwrap().is_empty());
            assert!(tmp.path().join("src/a.txt").exists());
            assert_eq!(app.queue.active(), 0, "nothing was queued");
            // on a second, deliberate yes it goes on
            focus(&mut app, "a.txt");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Right);
            press(&mut app, KeyCode::Enter);
            wait_idle(&mut app);
            assert!(!tmp.path().join("src/a.txt").exists());
        }

        #[test]
        fn a_delete_of_something_else_does_not_ask() {
            let (tmp, mut app, _fake) = app_with_dir_and_fake_trash();
            focus(&mut app, "a.txt");
            confirm_to(&mut app, KeyCode::F(5), "no-such-folder");
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 1), State::Failed);
            focus(&mut app, "d");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            assert!(app.dialog.is_none());
            wait_idle(&mut app);
            assert!(!tmp.path().join("src/d").exists());
        }

        // M4: overlap is by where the paths really are

        #[cfg(unix)]
        #[test]
        fn a_delete_spelled_through_a_link_is_held_behind_a_stopped_copy_of_the_real_folder() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            hold_a_txt(&mut app); // job 1: copy src/a.txt, held at its question
            let link = tmp.path().join("lnk");
            std::os::unix::fs::symlink(tmp.path().join("src"), &link).unwrap();
            let paths = vec![link.join("a.txt")];
            let what = What::Trash {
                paths: paths.clone(),
                expect: Vec::new(),
                blockers: Vec::new(),
            };
            app.enqueue(Plan::new(
                tasks::Kind::Trash,
                "a.txt".into(),
                "휴지통".into(),
                paths,
                what,
                JobKind::Copy,
            ));
            assert_eq!(app.queue.waiting(), 1);
            app.job.as_mut().unwrap().handle.cancel();
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 1), State::Cancelled);
            assert_eq!(state_of(&app, 2), State::Cancelled, "held");
            assert!(fake.trashed.lock().unwrap().is_empty());
            assert!(tmp.path().join("src/a.txt").exists());
        }

        // ---- second review ----

        #[test]
        fn a_question_opened_from_the_list_lets_the_next_ones_of_that_job_open_at_once() {
            let (tmp, mut app) = fixture_job();
            let more = ["b.txt", "c.txt", "d.txt"];
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            fs::write(tmp.path().join("src/d.txt"), "D").unwrap();
            for n in ["a.txt", "b.txt", "c.txt", "d.txt"] {
                fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
            }
            app.panels[0].reload();
            app.panels[1].reload();
            hold_first(&mut app, &tmp); // job 1 holds the slot
            select_names(&mut app, &["a.txt", "b.txt", "c.txt", "d.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter); // job 2: four conflicts, waits
            release(&mut app);
            open_question(&mut app); // Alt+J, Enter: the first one
            for _ in 0..=more.len() {
                press(&mut app, KeyCode::Char('s'));
                let start = Instant::now();
                while app.job.is_some() && app.dialog.is_none() {
                    app.tick();
                    assert!(start.elapsed() < Duration::from_secs(5));
                }
                if app.job.is_none() {
                    break;
                }
                assert!(app.dialog.is_some(), "the next one opens at once");
            }
            wait_idle(&mut app);
        }

        #[test]
        fn a_key_pressed_in_between_stops_the_questions_opening_by_themselves() {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("src/c.txt"), "C").unwrap();
            for n in ["a.txt", "b.txt", "c.txt"] {
                fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
            }
            app.panels[0].reload();
            app.panels[1].reload();
            hold_first(&mut app, &tmp);
            select_names(&mut app, &["a.txt", "b.txt", "c.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            release(&mut app);
            open_question(&mut app);
            press(&mut app, KeyCode::Char('s'));
            // the user does something else instead of waiting
            app.dialog = None;
            press(&mut app, KeyCode::Down);
            let start = Instant::now();
            while app.pending_conflict.is_none() && app.job.is_some() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            app.tick();
            assert!(app.dialog.is_none(), "waits for Alt+J again");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::Esc); // cancel the job
            wait_idle(&mut app);
        }

        #[test]
        fn the_guard_between_consecutive_questions_is_much_shorter() {
            let (tmp, mut app) = fixture_job();
            for n in ["a.txt", "b.txt"] {
                fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
            }
            app.panels[1].reload();
            app.mono = fake_mono;
            app.ask_guard = Duration::from_millis(400);
            select_names(&mut app, &["a.txt", "b.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            advance(401);
            press(&mut app, KeyCode::Char('s'));
            let start = Instant::now();
            while app.job.is_some() && app.dialog.is_none() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            assert!(app.dialog.is_some());
            advance(150); // past a quarter of the guard, far short of all of it
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
        }

        #[test]
        fn a_question_long_after_an_answer_gets_the_full_guard_again() {
            let (tmp, mut app) = fixture_job();
            for n in ["a.txt", "b.txt"] {
                fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
            }
            app.panels[1].reload();
            app.mono = fake_mono;
            app.ask_guard = Duration::from_millis(400);
            select_names(&mut app, &["a.txt", "b.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            advance(401);
            press(&mut app, KeyCode::Char('s'));
            advance(3000); // the next question comes a long time after the answer
            let start = Instant::now();
            while app.job.is_some() && app.dialog.is_none() {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            assert!(app.dialog.is_some());
            advance(150);
            press(&mut app, KeyCode::Char('s')); // a key in flight: swallowed
            assert!(app.dialog.is_some(), "still asking");
            advance(401); // the swallowed key restarted the guard
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
        }

        #[test]
        fn a_long_name_is_shortened_so_the_target_path_label_always_shows() {
            for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
                crate::i18n::with_lang(lang, || {
                    let (tmp, mut app) = fixture_job();
                    let long = "아주아주 긴 한글 파일 이름 ".repeat(5) + ".txt";
                    fs::write(tmp.path().join("src").join(&long), "L").unwrap();
                    app.panels[0].reload();
                    for pick in [vec![long.as_str()], vec![long.as_str(), "a.txt"]] {
                        select_names(&mut app, &pick);
                        press(&mut app, KeyCode::F(5));
                        let text = draw_text(&mut app, 80, 24);
                        let label = if lang == crate::i18n::Lang::Ko {
                            "대상 경로"
                        } else {
                            "target path"
                        };
                        assert!(text.contains(label), "{text}");
                        press(&mut app, KeyCode::Esc);
                        app.panels[0].selected.clear();
                    }
                });
            }
        }

        // ---- the guard slides; keys that are no answer put the question back ----

        const GUARD: u64 = 400;

        /// A copy of a.txt over an existing one: the question opens by itself
        /// right after the confirmation, with the real guard on the injected
        /// clock.
        fn question_at_t0() -> (TempDir, App) {
            let (tmp, mut app) = fixture_job();
            fs::write(tmp.path().join("dst/a.txt"), "OLD").unwrap();
            app.panels[1].reload();
            app.mono = fake_mono;
            app.ask_guard = Duration::from_millis(GUARD);
            confirm(&mut app, KeyCode::F(5), "a.txt");
            wait_dialog(&mut app);
            assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
            (tmp, app)
        }

        fn dst_a(tmp: &TempDir) -> String {
            fs::read_to_string(tmp.path().join("dst/a.txt")).unwrap()
        }

        fn finish_by_skipping(app: &mut App) {
            advance(GUARD + 1);
            if app.dialog.is_none() {
                press_mods(app, KeyCode::Char('j'), KeyModifiers::ALT);
                press(app, KeyCode::Enter);
            }
            press(app, KeyCode::Char('s'));
            wait_idle(app);
        }

        #[test]
        fn typing_into_a_window_a_key_opened_never_answers_the_question() {
            // Alt+F7 (find files) is not an answer: wherever in the guard it
            // is pressed, the question goes back and the find prompt gets "foo"
            for after in [0u64, 150, 300, 500] {
                let (tmp, mut app) = question_at_t0();
                advance(after);
                press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT);
                for c in ['f', 'o', 'o'] {
                    advance(120);
                    press(&mut app, KeyCode::Char(c));
                }
                match &app.dialog.as_ref().expect("the find prompt").0 {
                    Dialog::Input { value, .. } => assert_eq!(value, "foo", "after {after}"),
                    d => panic!("after {after} ms: {d:?}"),
                }
                assert_eq!(dst_a(&tmp), "OLD", "after {after} ms");
                assert!(app.pending_conflict.is_some(), "waiting, not lost");
                assert!(app.job.is_some());
                press(&mut app, KeyCode::Esc); // closes the find prompt
                finish_by_skipping(&mut app);
                assert_eq!(dst_a(&tmp), "OLD");
            }
        }

        #[test]
        fn a_function_key_or_ctrl_chord_puts_the_question_back_and_does_its_own_thing() {
            for (code, mods) in [
                (KeyCode::F(3), KeyModifiers::NONE),
                (KeyCode::Char('f'), KeyModifiers::CONTROL),
                (KeyCode::F(10), KeyModifiers::NONE),
            ] {
                let (tmp, mut app) = question_at_t0();
                assert!(app.ask_fresh.is_some());
                press_mods(&mut app, code, mods);
                assert!(
                    !matches!(app.dialog, Some((_, PendingAction::Conflict))),
                    "{code:?}"
                );
                assert!(app.pending_conflict.is_some(), "{code:?}: still waiting");
                assert!(app.ask_fresh.is_none() && app.ask_wanted.is_none());
                assert!(
                    app.queue.running().is_some_and(|j| j.asking),
                    "still listed"
                );
                assert!(
                    app.ask_notice().is_some_and(|n| n.contains("Alt+J")),
                    "notice"
                );
                assert_eq!(dst_a(&tmp), "OLD");
                // whatever the key opened is closed again
                app.dialog = None;
                app.viewer = None;
                app.screen = None;
                app.menu = None;
                app.cmdline = None;
                app.search = None;
                app.tree = None;
                app.filter_input = None;
                app.compare = None;
                app.dircmp = None;
                app.rename = None;
                app.job_list = None;
                app.running = true;
                // the job is still blocked and can be answered from the list
                finish_by_skipping(&mut app);
            }
        }

        #[test]
        fn letters_every_120_ms_for_two_seconds_never_answer() {
            let (tmp, mut app) = question_at_t0();
            for i in 0..17 {
                advance(120);
                press(&mut app, KeyCode::Char(['o', 's', 'c'][i % 3]));
                assert!(
                    matches!(app.dialog, Some((_, PendingAction::Conflict))),
                    "key {i} answered"
                );
            }
            assert_eq!(dst_a(&tmp), "OLD");
            // a pause as long as the guard, then an answer letter works
            advance(GUARD + 1);
            press(&mut app, KeyCode::Char('o'));
            wait_idle(&mut app);
            assert_eq!(dst_a(&tmp), "A");
        }

        #[test]
        fn a_letter_that_is_no_answer_is_a_sign_of_typing_and_restarts_the_guard() {
            let (tmp, mut app) = question_at_t0();
            advance(GUARD + 1); // the guard ran out
            press(&mut app, KeyCode::Char('x')); // no answer: typing
            advance(150);
            press(&mut app, KeyCode::Char('o'));
            assert!(app.dialog.is_some(), "swallowed");
            assert_eq!(dst_a(&tmp), "OLD");
            advance(GUARD + 1);
            press(&mut app, KeyCode::Char('o'));
            wait_idle(&mut app);
            assert_eq!(dst_a(&tmp), "A");
        }

        #[test]
        fn arrows_and_tab_after_the_guard_still_move_the_choice() {
            let (tmp, mut app) = question_at_t0();
            advance(GUARD + 1);
            press(&mut app, KeyCode::Right);
            press(&mut app, KeyCode::Left);
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Choice { selected, .. } => assert_eq!(*selected, 1),
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Enter); // the default: Skip
            wait_idle(&mut app);
            assert_eq!(dst_a(&tmp), "OLD");
        }

        #[test]
        fn questions_answered_at_a_normal_pace_still_work() {
            let (tmp, mut app) = fixture_job();
            for n in ["a.txt", "b.txt", "c.txt"] {
                fs::write(tmp.path().join("src").join(n), "NEW").unwrap();
                fs::write(tmp.path().join("dst").join(n), "OLD").unwrap();
            }
            app.panels[0].reload();
            app.panels[1].reload();
            app.mono = fake_mono;
            app.ask_guard = Duration::from_millis(GUARD);
            select_names(&mut app, &["a.txt", "b.txt", "c.txt"]);
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            wait_dialog(&mut app);
            for letter in ['o', 'o', 's'] {
                advance(700); // a person reading the question
                press(&mut app, KeyCode::Char(letter));
                let start = Instant::now();
                while app.job.is_some() && app.dialog.is_none() {
                    app.tick();
                    assert!(start.elapsed() < Duration::from_secs(5));
                }
            }
            wait_idle(&mut app);
            assert_eq!(dst_a(&tmp), "NEW");
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/b.txt")).unwrap(),
                "NEW"
            );
            assert_eq!(
                fs::read_to_string(tmp.path().join("dst/c.txt")).unwrap(),
                "OLD"
            );
        }

        #[test]
        fn mouse_paste_and_resize_events_do_not_answer() {
            use crossterm::event::{Event, MouseButton, MouseEvent, MouseEventKind};
            let (tmp, mut app) = question_at_t0();
            advance(GUARD + 1);
            let click = MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 3,
                row: 3,
                modifiers: KeyModifiers::NONE,
            };
            app.handle_event(Event::Mouse(click));
            app.handle_event(Event::Paste("o".into()));
            app.handle_event(Event::Resize(100, 30));
            assert!(matches!(app.dialog, Some((_, PendingAction::Conflict))));
            assert_eq!(dst_a(&tmp), "OLD");
            press(&mut app, KeyCode::Char('s'));
            wait_idle(&mut app);
        }

        #[test]
        fn a_large_extraction_question_goes_back_the_same_way() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            let id = app.job.as_ref().unwrap().id;
            app.pending_large = Some(5 << 30);
            app.ask_fresh = Some(id);
            app.open_pending_conflict();
            assert!(matches!(app.dialog, Some((_, PendingAction::ExtractLarge))));
            press_mods(&mut app, KeyCode::F(7), KeyModifiers::ALT);
            assert!(!matches!(
                app.dialog,
                Some((_, PendingAction::ExtractLarge))
            ));
            assert_eq!(app.pending_large, Some(5 << 30), "waiting, not lost");
            assert!(app.ask_fresh.is_none());
            app.dialog = None;
            app.job.as_mut().unwrap().handle.cancel();
            wait_idle(&mut app);
        }

        #[test]
        fn a_rename_failure_notice_waits_for_a_calm_screen_and_is_not_lost() {
            let (_tmp, mut app) = fixture_job();
            press(&mut app, KeyCode::Char(':')); // the command line has the keys
            assert!(app.cmdline.is_some());
            app.notice_stranded("boom", &[("a.tmp".into(), "a.txt".into())]);
            assert!(app.dialog.is_none(), "not over the command line");
            assert!(app.status.as_deref().unwrap_or("").contains("a.tmp"));
            press(&mut app, KeyCode::Esc);
            app.tick();
            assert!(
                matches!(app.dialog, Some((_, PendingAction::Notice))),
                "shown once the screen is calm"
            );
        }

        // N5: the notice does not hide a fresh message

        #[test]
        fn the_waiting_question_notice_shares_the_line_with_a_message_in_both_languages() {
            for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
                crate::i18n::with_lang(lang, || {
                    let (tmp, mut app) = fixture_job();
                    fs::write(tmp.path().join("dst/b.txt"), "OLDB").unwrap();
                    app.panels[1].reload();
                    hold_first(&mut app, &tmp);
                    confirm(&mut app, KeyCode::F(5), "b.txt");
                    release(&mut app);
                    wait_pending_question(&mut app);
                    app.tick();
                    let wide = "새 메시지 ".repeat(30);
                    for msg in ["새 메시지", wide.as_str()] {
                        app.status = Some(msg.to_string());
                        let text = draw_text(&mut app, 80, 24);
                        let line = text
                            .lines()
                            .find(|l| l.contains("Alt+J"))
                            .unwrap_or_else(|| panic!("no notice: {text}"));
                        assert!(line.contains("F9"), "{line}");
                        assert!(
                            line.contains("메시지") || line.contains("새"),
                            "the message stays: {line}"
                        );
                        assert!(unicode_width::UnicodeWidthStr::width(line) <= 80, "{line}");
                    }
                    press(&mut app, KeyCode::Esc);
                    app.queue.drop_waiting();
                });
            }
        }

        // N4: a folder is held to its kind only

        #[test]
        fn a_folder_that_lost_an_entry_while_its_delete_waited_is_still_deleted() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            hold_a_txt(&mut app);
            focus(&mut app, "d");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter); // job 2: delete d, waits
            // something is moved out of it meanwhile: the folder's own time moves
            fs::rename(
                tmp.path().join("src/d/inner.txt"),
                tmp.path().join("moved-out.txt"),
            )
            .unwrap();
            release(&mut app);
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 2), State::Done, "{}", note_of(&app, 2));
            assert_eq!(fake.trashed.lock().unwrap().len(), 1);
        }

        #[test]
        fn a_folder_that_became_a_file_is_not_deleted() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            hold_a_txt(&mut app);
            focus(&mut app, "d");
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            fs::remove_dir_all(tmp.path().join("src/d")).unwrap();
            fs::write(tmp.path().join("src/d"), "now a file").unwrap();
            release(&mut app);
            wait_idle(&mut app);
            assert!(fake.trashed.lock().unwrap().is_empty());
            assert_eq!(state_of(&app, 2), State::Failed);
        }

        // M4 leftover: spelled through a link, caught by the worker

        #[cfg(unix)]
        #[test]
        fn a_delete_through_a_link_after_a_problem_job_is_stopped_by_the_worker() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            focus(&mut app, "a.txt");
            confirm_to(&mut app, KeyCode::F(5), "no-such-folder"); // job 1 fails
            wait_idle(&mut app);
            assert_eq!(state_of(&app, 1), State::Failed);
            let link = tmp.path().join("lnk");
            std::os::unix::fs::symlink(tmp.path().join("src"), &link).unwrap();
            app.queue_trash(vec![link.join("a.txt")], false);
            wait_idle(&mut app);
            assert!(tmp.path().join("src/a.txt").exists());
            assert!(fake.trashed.lock().unwrap().is_empty());
            assert_eq!(state_of(&app, 2), State::Failed);
            assert!(note_of(&app, 2).contains("#1"), "{}", note_of(&app, 2));
            // trying again asks: the stopped delete is listed
            assert!(app.earlier_problem(&[link.join("a.txt")], None).is_some());
        }

        // Lows

        #[test]
        fn the_note_about_held_jobs_does_not_call_them_all_deletes() {
            for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
                crate::i18n::with_lang(lang, || {
                    let n = held_note(2);
                    assert!(
                        !n.contains("삭제") && !n.to_lowercase().contains("delete"),
                        "{n}"
                    );
                });
            }
        }

        #[test]
        fn the_state_column_shows_how_many_were_left_in_full() {
            let mut q: tasks::Queue<()> = tasks::Queue::new();
            let m = tasks::Meta {
                kind: tasks::Kind::Copy,
                from: "src".into(),
                to: "dst".into(),
                paths: vec![PathBuf::from("/s")],
                ..Default::default()
            };
            let id = q.enqueue(m, ()).id;
            q.next_start();
            q.finish_holding(id, State::Partial, None, &[PathBuf::from("/s")], 10);
            crate::i18n::with_lang(crate::i18n::Lang::En, || {
                let row = tasks::row_text(q.get(id).unwrap());
                assert!(row.contains("done, 10 left "), "{row}");
            });
            crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
                let row = tasks::row_text(q.get(id).unwrap());
                assert!(row.contains("완료·10개 못함 "), "{row}");
            });
        }

        #[test]
        fn what_the_user_selects_again_while_the_job_runs_stays_selected() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp); // job 1 copies a.txt, held
            select_names(&mut app, &["a.txt"]); // selected again while it runs
            app.job
                .as_ref()
                .unwrap()
                .handle
                .answer(ConflictAnswer::Overwrite); // so a.txt is done
            wait_idle(&mut app);
            assert!(
                app.panels[0].selected.contains(OsStr::new("a.txt")),
                "{:?}",
                app.panels[0].selected
            );
        }

        #[test]
        fn the_question_line_shows_the_end_of_a_long_destination() {
            let (tmp, mut app) = fixture_job();
            let deep = tmp
                .path()
                .join("dst")
                .join("a-very-long-folder-name-".repeat(3));
            fs::create_dir_all(deep.join("final-end")).unwrap();
            fs::write(deep.join("final-end/a.txt"), "OLD").unwrap();
            app.panels[1].reload();
            focus(&mut app, "a.txt");
            confirm_to(
                &mut app,
                KeyCode::F(5),
                &deep.join("final-end").to_string_lossy(),
            );
            wait_dialog(&mut app);
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("final-end"), "{text}");
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
        }

        #[test]
        fn the_copy_prompt_names_what_it_will_copy() {
            let (_tmp, mut app) = fixture_job();
            select_names(&mut app, &["a.txt", "b.txt"]);
            press(&mut app, KeyCode::F(5));
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Input { prompt, .. } => {
                    assert!(prompt.contains("a.txt") && prompt.contains('2'), "{prompt}");
                }
                d => panic!("{d:?}"),
            }
            press(&mut app, KeyCode::Esc);
            // one item: its name
            let (_tmp, mut app) = fixture_job();
            focus(&mut app, "b.txt");
            press(&mut app, KeyCode::F(6));
            match &app.dialog.as_ref().unwrap().0 {
                Dialog::Input { prompt, .. } => assert!(prompt.contains("b.txt"), "{prompt}"),
                d => panic!("{d:?}"),
            }
        }

        // M3: a delete that waited compares size and time too

        #[test]
        fn a_queued_delete_holds_when_the_file_changed_size_or_time() {
            let (tmp, mut app, fake) = app_with_dir_and_fake_trash();
            let src = tmp.path().join("src");
            fs::write(src.join("grew.txt"), "1").unwrap();
            fs::write(src.join("touched.txt"), "same").unwrap();
            app.panels[0].reload();
            hold_a_txt(&mut app);
            select_names(&mut app, &["grew.txt", "touched.txt"]);
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            fs::write(src.join("grew.txt"), "12345").unwrap();
            let f = fs::File::options()
                .write(true)
                .open(src.join("touched.txt"))
                .unwrap();
            f.set_modified(std::time::SystemTime::now() + Duration::from_secs(3600))
                .unwrap();
            drop(f);
            release(&mut app);
            wait_idle(&mut app);
            assert!(src.join("grew.txt").exists() && src.join("touched.txt").exists());
            assert!(fake.trashed.lock().unwrap().is_empty());
            assert_eq!(state_of(&app, 2), State::Failed);
            assert!(note_of(&app, 2).contains("바뀌어"), "{}", note_of(&app, 2));
        }

        // M5: quit waits for a delete too

        #[test]
        fn quit_waits_for_a_running_delete_and_says_when_it_could_not() {
            let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("src");
            fs::create_dir_all(&src).unwrap();
            fs::write(src.join("f.txt"), "x").unwrap();
            let fake = Arc::new(FakeTrash::new());
            *fake.gate.lock().unwrap() = Some(Arc::clone(&released));
            let mut app = App::with_trash(src.clone(), src.clone(), fake);
            press(&mut app, KeyCode::Down);
            press(&mut app, KeyCode::F(8));
            press(&mut app, KeyCode::Enter);
            press(&mut app, KeyCode::F(10));
            press(&mut app, KeyCode::Enter);
            assert!(!app.running);
            // the delete is stuck: the wait ends at the limit and says so
            assert!(!app.finish_jobs(Duration::from_millis(50)));
            assert!(
                app.unfinished_note().contains("삭제"),
                "{}",
                app.unfinished_note()
            );
            released.store(true, std::sync::atomic::Ordering::SeqCst);
            assert!(app.finish_jobs(Duration::from_secs(5)));
            assert!(app.task.is_none(), "its end was taken in");
        }

        #[test]
        fn a_stopped_copy_that_did_not_end_in_time_names_the_backup_risk() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            let note = app.unfinished_note();
            assert!(note.contains(".hdir-") && note.contains("백업"), "{note}");
            app.abort_jobs();
            assert!(app.finish_jobs(Duration::from_secs(5)));
            assert_eq!(app.unfinished_note(), "", "nothing left to say");
        }

        // Low

        #[test]
        fn the_waiting_and_failed_counts_survive_a_long_name_at_80_columns() {
            let (tmp, mut app) = fixture_job();
            let long = "아주아주 긴 한글 파일 이름 ".repeat(6) + ".txt";
            fs::write(tmp.path().join("src").join(&long), "L").unwrap();
            app.panels[0].reload();
            app.term_width = 80;
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            let mut view = ProgressView::new(JobKind::Copy);
            view.files_total = 10;
            view.files_done = 3;
            view.bytes_total = 100;
            view.bytes_done = 45;
            view.current = Some(PathBuf::from("/x").join(&long));
            app.queue.set_progress(
                1,
                tasks::Progress {
                    done: 3,
                    total: 10,
                    percent: 45,
                },
            );
            let line = app.with_queue_note(view.status_line());
            assert!(
                unicode_width::UnicodeWidthStr::width(line.as_str()) <= 80,
                "{line}"
            );
            assert!(line.contains("· 대기 1"), "{line}");
            assert!(line.contains("복사 중 3/10 · 45%"), "{line}");
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
        }

        #[test]
        fn closing_the_list_keeps_failures_that_were_never_drawn() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(6), "b.txt");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            // the list is open; a job fails behind the user's back
            fs::remove_file(tmp.path().join("src/b.txt")).unwrap();
            release(&mut app);
            wait_idle(&mut app);
            press(&mut app, KeyCode::Esc); // closed without ever drawing the failure
            assert!(app.queue.has_problem(), "still there to be seen");
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            let text = draw_text(&mut app, 80, 24);
            assert!(text.contains("#2") && text.contains("실패"), "{text}");
            press(&mut app, KeyCode::Esc);
            assert!(!app.queue.has_problem(), "dismissed once it was shown");
        }

        #[test]
        fn the_cursor_never_lands_on_a_live_job_when_finished_ones_go() {
            let (tmp, mut app) = fixture_job();
            hold_first(&mut app, &tmp);
            confirm(&mut app, KeyCode::F(5), "b.txt");
            // finished rows below the live ones
            for i in 0..tasks::HISTORY_CAP + 2 {
                let m = tasks::Meta {
                    kind: tasks::Kind::Copy,
                    from: format!("f{i}"),
                    to: "t".into(),
                    paths: vec![],
                    destructive: false,
                    ..Default::default()
                };
                let id = app.queue.enqueue(m, dummy_queued()).id;
                app.queue.finish(id, State::Failed, None);
            }
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            press(&mut app, KeyCode::End); // the oldest finished row
            let on = app.job_list.unwrap().id.unwrap();
            // a newer failure evicts it
            let m = tasks::Meta {
                kind: tasks::Kind::Copy,
                ..Default::default()
            };
            let id = app.queue.enqueue(m, dummy_queued()).id;
            app.queue.finish(id, State::Failed, None);
            assert!(
                app.queue.get(on).is_none(),
                "the oldest finished row was dropped"
            );
            press(&mut app, KeyCode::Delete);
            assert_eq!(
                app.queue.running().unwrap().state,
                State::Running,
                "the live job is untouched"
            );
            assert_eq!(app.queue.waiting(), 1);
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::Esc);
            wait_idle(&mut app);
        }

        fn dummy_queued() -> Queued {
            Queued {
                what: What::Batches(Vec::new()),
                kind: JobKind::Copy,
                src_panel: 0,
                src_at: (None, PathBuf::new()),
            }
        }

        #[test]
        fn a_full_line_keeps_the_folder_compare_plan() {
            let (l, r) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            fs::write(l.path().join("only left.txt"), "L").unwrap();
            let mut app = App::new(l.path().to_path_buf(), r.path().to_path_buf());
            press_mods(&mut app, KeyCode::Char('y'), KeyModifiers::CONTROL);
            let start = Instant::now();
            while app.dircmp.as_ref().is_some_and(|v| v.running()) {
                app.tick();
                assert!(start.elapsed() < Duration::from_secs(5));
            }
            for _ in 0..=tasks::WAITING_CAP {
                let id = app
                    .queue
                    .enqueue(
                        tasks::Meta {
                            kind: tasks::Kind::Copy,
                            ..Default::default()
                        },
                        dummy_queued(),
                    )
                    .id;
                let _ = id;
            }
            press(&mut app, KeyCode::F(5));
            press(&mut app, KeyCode::Enter);
            assert!(
                app.dircmp.is_some(),
                "the page and its plan are still there"
            );
            assert!(
                app.status.as_deref().unwrap().contains("가득"),
                "{:?}",
                app.status
            );
            app.queue.drop_waiting();
        }

        #[test]
        fn a_delete_worker_that_dies_is_reported() {
            let (_t, mut app) = fixture_job();
            let (tx, rx) = std::sync::mpsc::channel::<BgResult>();
            let id = app
                .queue
                .enqueue(
                    tasks::Meta {
                        kind: tasks::Kind::Trash,
                        destructive: true,
                        ..Default::default()
                    },
                    dummy_queued(),
                )
                .id;
            app.queue.next_start();
            app.task_job = Some(id);
            app.task = Some(BgTask {
                rx,
                kind: BgKind::Trash,
            });
            drop(tx);
            app.tick();
            assert!(
                app.status.as_deref().unwrap().contains("삭제"),
                "{:?}",
                app.status
            );
            assert_eq!(state_of(&app, id), State::Failed);
            assert!(note_of(&app, id).contains("중단"), "{}", note_of(&app, id));
        }

        #[test]
        fn the_list_follows_the_menu_keys_of_the_preset() {
            let (_t, mut app) = configured("[keys]\npreset = \"vim\"\n", Some("truecolor"));
            for i in 0..3 {
                let id = app
                    .queue
                    .enqueue(
                        tasks::Meta {
                            kind: tasks::Kind::Copy,
                            from: format!("f{i}"),
                            ..Default::default()
                        },
                        dummy_queued(),
                    )
                    .id;
                app.queue.next_start();
                app.queue.finish(id, State::Done, None);
            }
            press_mods(&mut app, KeyCode::Char('j'), KeyModifiers::ALT);
            let first = app.list_row();
            press(&mut app, KeyCode::Char('j'));
            assert_eq!(app.list_row(), first + 1);
            press(&mut app, KeyCode::Char('k'));
            assert_eq!(app.list_row(), first);
        }

        #[test]
        fn the_key_is_configurable_and_listed() {
            assert_eq!(Action::from_name("job_list"), Some(Action::JobList));
            let (_t, mut app) = fixture();
            press(&mut app, KeyCode::F(9));
            assert!(menu_items(&app)[MENU_JOBS].contains("Alt+J"));
            for _ in 0..MENU_JOBS {
                press(&mut app, KeyCode::Down);
            }
            press(&mut app, KeyCode::Enter);
            assert!(app.job_list.is_some(), "the menu entry opens the list");
            press(&mut app, KeyCode::Esc);
            press(&mut app, KeyCode::F(1));
            let lines = app.screen.as_ref().unwrap().lines.join("\n");
            assert!(
                lines.contains("작업 목록") && lines.contains("Alt+J"),
                "{lines}"
            );
        }
    }
}
