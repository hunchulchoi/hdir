//! Application state and key handling (no terminal IO).

use std::collections::{HashMap, VecDeque};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};

use crate::assoc::{self, AssocRule, DefaultAction, RunMode};
use crate::cmdline::{self, CdTarget, CmdEvent, CmdLine, History, LocationCmd, SshLineError};
use crate::config::{self, Mode, Settings};
use crate::dialog::{self, Dialog, DialogResult};
use crate::editor::{self, EditResult, EditorRunner};
use crate::fs_ops::{self};
use crate::fs_ops::{OpOutcome, OpReport};
use crate::job::{
    ConflictAnswer, DeleteSpec, ExtractSpec, JobEvent, JobHandle, JobKind, JobSpec, ProgressView,
};
use crate::keymap::{Action, Context};
use crate::launcher::{self, SharedLauncher};
use crate::loader::Loader;
use crate::menu::{self, Menu, MenuEvent};
use crate::panel::{AsyncEnter, EntryKind, LoadKind, LoadRequest, Panel};
use crate::panels_layout::{Input, OtherView, Rule, compute, is_single};
use crate::permdel::{Kind as PermKind, Target as PermTarget};
use work::{Hands, Work, or_not_run};

use crate::cron_view::{CronForm, CronPane};
use crate::docker_view::DockerPane;
use crate::du_view::{self, DuPane};
use crate::follow_view::{self, FollowPane};
use crate::git_view::GitPane;
use crate::help_table;
use crate::monitor_view::{self, MonitorPane};
use crate::packages_view::PackagesPane;
use crate::preview::{self, Preview};
use crate::preview_sched::{self, CacheKey, Candidate, Preloader, PreviewCache, Workers};
use crate::remote::{self, SshTarget};
use crate::remote_ops::{self, EditCopy};
use crate::screen::{self, Page, TextScreen};
use crate::servers::{self, Server, SshHost};
use crate::services_view::ServicesPane;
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

fn server_link_end(r: Result<(), String>, name: &str) -> PermResult {
    match r {
        Ok(()) => Ok(PermEnd::Done(crate::tr!(
            "심볼릭 링크 생성 완료: {name}",
            "Created symlink: {name}"
        ))),
        Err(e) if e == crate::session::cancelled_msg() => Ok(PermEnd::Cancelled(crate::tr!(
            "심볼릭 링크 생성 취소됨: 서버에는 만들어졌을 수 있음: {name}",
            "Symlink cancelled: it may have been made on the server: {name}"
        ))),
        Err(e) => Err(e),
    }
}

/// What the job list shows a permission change or link worked on.
fn perm_what(op: &str, paths: &[PathBuf]) -> String {
    let first = paths.first().and_then(|p| p.file_name());
    let mut what = op.to_string();
    if let Some(name) = first {
        what.push(' ');
        what.push_str(&name.to_string_lossy());
    }
    if paths.len() > 1 {
        what.push_str(&format!(" +{}", paths.len() - 1));
    }
    what
}

/// What the job list needs to know about a job that is not in the queue.
#[derive(Default)]
struct BesideRow {
    /// Never a queue job's id, and never used twice.
    id: JobId,
    what: String,
}

/// Background archive creation (`.zip` / `.tar.gz`) state.
struct PackJob {
    row: BesideRow,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<Option<crate::archive_io::PackReport>, String>>,
    dest: PathBuf,
}

/// How making the archive at `dest` ended, in words; `None`: the worker left
/// without saying.
fn pack_ending(
    res: Option<Result<Option<crate::archive_io::PackReport>, String>>,
    dest: &Path,
) -> (tasks::State, String) {
    match res {
        Some(Ok(Some(report))) => {
            let name = dest
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("archive");
            let size = crate::ui::human_size(report.bytes);
            let entries = report.entries;
            let skipped = report.skipped;
            if let Some(why) = report.unsure {
                let m = crate::tr!(
                    "압축 파일은 만들었지만 아직 디스크에 없을 수 있음: {name} ({why})",
                    "The archive is there but may not be on the disk yet: {name} ({why})"
                );
                (tasks::State::Partial, m)
            } else if skipped > 0 {
                let m = crate::tr!(
                    "압축 완료: {name} ({size}, {entries}개, 건너뜀 {skipped}개)",
                    "Created archive: {name} ({size}, {entries} items, skipped {skipped})"
                );
                (tasks::State::Partial, m)
            } else {
                let m = crate::tr!(
                    "압축 완료: {name} ({size}, {entries}개)",
                    "Created archive: {name} ({size}, {entries} items)"
                );
                (tasks::State::Done, m)
            }
        }
        Some(Ok(None)) => {
            let m = crate::i18n::t("압축 생성 취소됨", "Archive creation cancelled");
            (tasks::State::Cancelled, m.into())
        }
        Some(Err(e)) => {
            let m = crate::tr!("압축 생성 실패: {e}", "Archive failed: {e}");
            (tasks::State::Failed, m)
        }
        None => {
            let m = crate::i18n::t(
                "압축 작업이 비정상 종료됨",
                "Archive worker stopped unexpectedly",
            );
            (tasks::State::Failed, m.into())
        }
    }
}

/// Background chmod / chown / toggle-exec / symlink job state.
struct PermJob {
    row: BesideRow,
    cancel: Arc<AtomicBool>,
    rx: Receiver<PermResult>,
}

/// The least time a permission job gets to stop when hdir quits.
const PERM_STOP_MIN: Duration = Duration::from_millis(300);

/// How a permission job ended when nothing failed; the text is for the
/// status line.
enum PermEnd {
    Done(String),
    /// Some items are changed and `left` failed.
    Partial {
        text: String,
        left: usize,
    },
    /// Stopped on the way: some items are changed.
    Cancelled(String),
}

/// `Err`: something failed (the rest may be changed).
type PermResult = Result<PermEnd, String>;

fn local_perm_end(r: crate::perms::BatchReport, ko: &str, en: &str) -> PermResult {
    let text = r.summary(ko, en);
    if r.changed > 0 && !r.failed.is_empty() {
        // cancelled on the way, how many are left is not known
        let left = if r.cancelled { 0 } else { r.failed.len() };
        Ok(PermEnd::Partial { text, left })
    } else if !r.failed.is_empty() {
        Err(text)
    } else if r.cancelled {
        Ok(PermEnd::Cancelled(text))
    } else {
        Ok(PermEnd::Done(text))
    }
}

fn server_perm_end(r: Result<(), String>, ko: &str, en: &str, done: String) -> PermResult {
    match r {
        Ok(()) => Ok(PermEnd::Done(done)),
        Err(e) if e == crate::session::cancelled_msg() => Ok(PermEnd::Cancelled(crate::tr!(
            "{ko} 취소됨: 일부는 이미 바뀌었을 수 있고, 서버에서 계속될 수 있음",
            "{en} cancelled: some items may be changed already, and it may continue on the server"
        ))),
        Err(e) => Err(e),
    }
}

/// The status line while a finished checksum waits for its turn.
fn checksum_waits_msg() -> &'static str {
    crate::i18n::t(
        "체크섬 계산 완료: 열린 창이나 입력을 마치면 결과가 나옵니다",
        "Checksum done: finish the open window or input to see it",
    )
}

/// How a checksum ended, for the job list (`None`: the worker sent nothing).
fn checksum_end(msg: Option<&ChecksumResult>) -> (tasks::State, String) {
    use crate::i18n::t;
    use tasks::State::{Cancelled, Done, Failed};
    let Some(msg) = msg else {
        let m = t(
            "체크섬 계산 실패: 작업이 결과 없이 끝남",
            "Checksum failed: the worker ended without a result",
        );
        return (Failed, m.into());
    };
    match msg {
        ChecksumResult::Single { source, result } => match result {
            Ok(Some(_)) => (Done, t("체크섬 계산 완료", "Checksum done").into()),
            Ok(None) => (
                Cancelled,
                t("체크섬 계산 취소됨", "Checksum cancelled").into(),
            ),
            Err(e) => {
                let name = crate::dialog::middle(&source.name, 30);
                let m = crate::tr!(
                    "체크섬 계산 실패: {name}: {e}",
                    "Checksum failed: {name}: {e}"
                );
                (Failed, m)
            }
        },
        ChecksumResult::Compare {
            left,
            right,
            result,
        } => match result {
            Ok(Some((l, r))) => {
                let same = crate::checksum::compare_lines(left, l, right, r).0;
                let m = if same {
                    t("체크섬 일치", "Checksums match")
                } else {
                    t("체크섬 불일치", "Checksums differ")
                };
                (Done, m.into())
            }
            Ok(None) => {
                let m = t("체크섬 비교 취소됨", "Checksum compare cancelled");
                (Cancelled, m.into())
            }
            Err(e) => (
                Failed,
                crate::tr!("체크섬 비교 실패: {e}", "Checksum compare failed: {e}"),
            ),
        },
    }
}

/// Background SHA-256 / MD5 calculation state.
struct ChecksumJob {
    row: BesideRow,
    cancel: Arc<AtomicBool>,
    rx: Receiver<ChecksumResult>,
}

enum ChecksumResult {
    Single {
        source: crate::checksum::Source,
        result: Result<Option<crate::checksum::Digests>, String>,
    },
    Compare {
        left: crate::checksum::Source,
        right: crate::checksum::Source,
        /// The error names the file it is about.
        result: Result<Option<(crate::checksum::Digests, crate::checksum::Digests)>, String>,
    },
}

/// What a currently open dialog will do once answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingAction {
    /// An alias that uses the panel not on screen: the expanded command line,
    /// run exactly as shown.
    RunAlias {
        cmd: String,
        at: PanelsAt,
    },
    /// A message to read; Enter or Esc closes it.
    Notice,
    /// The panel shell and what runs in it are ended.
    EndShell,
    /// The cleanup view: these go to the trash, each checked again first.
    CleanupTrash {
        items: Vec<crate::cleanup::Candidate>,
    },
    /// Run the commands that install a newer hdir.
    Update(update_glue::UpdateJob),
    /// Run the commands that change packages (HDIR-340).
    Packages(Box<packages_glue::PackagesJob>),
    /// Alt+F5: archive destination path input.
    Pack {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
    },
    /// Confirm overwriting an existing archive file.
    PackOverwrite {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        kind: crate::archive::Kind,
    },
    /// Checksum dialog: copy SHA-256 (0), copy MD5 (1), or close (2).
    Checksum {
        sha256: String,
        md5: String,
    },
    /// chmod input dialog (`755`, `0644 -R`, `rwxr-xr-x`).
    Chmod {
        paths: Vec<PathBuf>,
        remote: Option<Arc<RemoteSession>>,
    },
    /// chown input dialog (`user`, `user:group`, `:group`, optional `-R`).
    Chown {
        paths: Vec<PathBuf>,
        remote: Option<Arc<RemoteSession>>,
    },
    /// ln -s link name input dialog.
    MakeSymlink {
        target: PathBuf,
        dest_dir: PathBuf,
        remote: Option<Arc<RemoteSession>>,
    },
    Mkdir {
        at: PanelsAt,
    },
    NewFile {
        at: PanelsAt,
    },
    /// `+` / `-`: the pattern of the files to select / unselect.
    SelectPattern {
        select: bool,
    },
    /// Alt+F7, first question: the name pattern.
    FindName,
    /// Ctrl+G: the path to go to.
    GoToPath,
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
        /// The jobs the question listed.
        asked: Vec<JobId>,
    },
    /// The same for a local permanent delete, after its red question.
    DeletePermanentAfterProblem {
        targets: Vec<crate::permdel::Target>,
        asked: Vec<JobId>,
    },
    /// The same for the cleanup view's delete.
    CleanupTrashAfterProblem {
        items: Vec<crate::cleanup::Candidate>,
        asked: Vec<JobId>,
    },
    /// The same for a permanent delete on a server (the red question).
    RemoteDeleteAfterProblem {
        panel: usize,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        names: Vec<OsString>,
    },
    /// Delete this `Host` of the ssh config? (Cancel is the default.)
    ServerDelete {
        panel: usize,
        name: String,
        file: PathBuf,
        /// The file as it was when the question was asked.
        seen: Vec<u8>,
    },
    /// The aliases popup asked: delete this alias? (Cancel is the default.)
    AliasDelete {
        name: String,
    },
    /// F4 on a file the person may not write: edit it with `sudo -e`. The
    /// path (and the server, when it is on one) is what was under the cursor
    /// when the question opened.
    SudoEdit {
        path: PathBuf,
        session: Option<Arc<RemoteSession>>,
    },
    /// End a process listed by the monitor (a bare Enter cancels).
    KillProcess {
        pid: u32,
        name: String,
    },
    /// The delete of a crontab job, to be answered.
    CronDelete(Box<crate::cron_view::Change>),
    FailLogClear(crate::failure_log::Snapshot),
    FailLogRemove(Box<crate::failure_log::Entry>),
    /// To open a repository with unknown settings: git's folder of it, and
    /// which settings were shown.
    GitTrust(Box<(PathBuf, crate::git_trust::Seal)>),
    /// To edit what a link of the Git pane leads to, out of the repository.
    GitEdit(PathBuf),
    /// To stage or unstage with what was asked about: the order has the yes.
    GitWrite(Box<crate::git_do::Order>),
    /// Push this, or fetch it from another computer; the question was made for
    /// a screen of this size.
    GitPush(Box<crate::git_do::Order>, (u16, u16)),
    /// Do it with one of these remotes.
    GitRemote(Box<crate::git_do::Order>, Vec<String>),
    /// Fetch, pull or push.
    GitTalk,
    /// The name of a new branch, for the repository with this top.
    GitBranch(PathBuf),
    /// The message of a new stash, for the repository with this top; `true`:
    /// ask about the files that are not tracked then.
    GitStash(PathBuf, bool),
    /// Which files go into this one.
    GitStashWhat(PathBuf, String),
    /// To stop the git that changes the repository.
    GitStop,
    /// An action on a unit listed by the Services pane.
    ServiceOp {
        op: crate::services::Op,
        scope: crate::services::Scope,
        unit: String,
    },
    /// An action on a container listed by the Docker pane.
    DockerOp {
        op: crate::docker::Op,
        id: String,
        name: String,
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
    /// Delete for good, skipping the trash (Shift+F8): the exact items the
    /// user was asked about, as they were when the dialog opened.
    DeletePermanent {
        panel: usize,
        cwd: PathBuf,
        targets: Vec<crate::permdel::Target>,
    },
    /// Destination prompt for F5 (copy) / F6 (move).
    Transfer {
        kind: JobKind,
        sources: Vec<PathBuf>,
        /// The panels when it opened: a connect or a load may change them
        /// before Enter, and the names belong to what was shown then.
        at: PanelsAt,
    },
    /// "Cancel every job and quit?" of the job window (HDIR-337).
    CancelAllQuit {
        cd: bool,
        ctx: Context,
    },
    /// "Really quit?"; `cd` = the shell follows the active panel when it
    /// ends (the key that opened the question decides, a second quit key
    /// overrides it). `ctx` is the keymap table the question was opened from
    /// (Panel or Trash): a second quit key is looked up there. It is the one
    /// quit question: jobs, tasks and uploads are named in its text.
    Quit {
        cd: bool,
        ctx: Context,
    },
    /// Answer to a worker's overwrite question.
    Conflict,
    /// The extraction job asks "it is big, go on?".
    ExtractLarge,
    TrashPurge {
        panel: usize,
        entries: Vec<TrashEntry>,
    },
    /// Trash view: the number of days for "select older than".
    TrashSelectOlder {
        panel: usize,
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
    /// The socket of `target` as `ssh -G` named it, once asked.
    socket: Option<Option<PathBuf>>,
    /// Set when the attempt is given up: its worker stops waiting.
    cancel: Arc<AtomicBool>,
    /// Why this connection shares nothing, when hdir's socket cannot be used.
    unshared: Option<String>,
}

impl ConnectJob {
    /// The server, as the user calls it.
    fn name(&self) -> &str {
        match &self.kind {
            ConnectKind::New { server, .. } => &server.name,
            ConnectKind::Reconnect(s) => &s.name,
        }
    }

    /// Go on as the login left it. A session that is there keeps its socket,
    /// so only a new one can do without.
    fn take_sharing(&mut self, sharing: session::Sharing) -> Result<(), String> {
        let session::Sharing::Without(why) = sharing else {
            return Ok(());
        };
        if matches!(self.kind, ConnectKind::Reconnect(_)) {
            return Err(crate::tr!(
                "{why}. 그 파일을 지우고 서버를 다시 선택해 연결하세요",
                "{why}. Remove that file and pick the server again"
            ));
        }
        self.target = self.target.without_sharing();
        self.unshared = Some(why);
        Ok(())
    }
}

/// Why the socket of `job` is not to be used, asking ssh for its name.
fn blocked_socket(cmd: &dyn Cmd, job: &mut ConnectJob) -> Option<String> {
    #[cfg(unix)]
    if remote::uses_master(&job.target) {
        let socket = crate::ssh_socket::socket_of(cmd, &job.target, &job.cancel);
        let why = crate::ssh_socket::blocked(socket.as_deref());
        job.socket = Some(socket);
        return why;
    }
    let _ = (cmd, job);
    None
}

/// Whether another hdir was starting the master of `job`, and has made it
/// (the login on the terminal would have to wait for it otherwise).
fn another_made_master(cmd: &dyn Cmd, job: &mut ConnectJob) -> bool {
    #[cfg(unix)]
    if remote::uses_master(&job.target) {
        return crate::ssh_socket::another_made_one(
            cmd,
            &job.target,
            job.socket.as_ref().and_then(Option::as_deref),
            crate::ssh_socket::LOCK_WAIT,
            &job.cancel,
        );
    }
    let _ = (cmd, job);
    false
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
        /// Said with the connection: it shares nothing, and why.
        note: Option<String>,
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
    /// Alt+W: copy path format & separator choices.
    CopyPath(Vec<(crate::clipboard::PathFormat, crate::clipboard::JoinSep)>),
    /// Alt+F1/F2 location picker for `panel`; `rows` are parallel to the
    /// menu items, `query` is what was typed to narrow them.
    Location {
        panel: usize,
        query: String,
        rows: Vec<crate::locations::Row>,
    },
    /// What can be done with a row of that list (Tab).
    ServerActions {
        panel: usize,
        query: String,
        row: Option<crate::locations::Row>,
        acts: Vec<server_glue::Act>,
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
    /// A fuzzy search: when its first hits came (the cursor lands a
    /// gathering period later, or when the walk ends).
    first_hit: Option<std::time::SystemTime>,
    scanned: usize,
    errors: usize,
    /// A fuzzy search: every match so far (more than the cap is kept).
    matched: usize,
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
    /// The panel showed a server when the choice was made.
    remote: bool,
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

/// The title of the favorites window and its first row.
fn favorites_title() -> &'static str {
    crate::i18n::t("즐겨찾기", "Favorites")
}

fn favorites_add_row() -> String {
    crate::i18n::t("+ 현재 폴더 추가", "+ Add current folder").into()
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

/// How long `cd` waits for its look-up before it goes on without it.
const CD_WAIT: Duration = Duration::from_millis(150);
/// `cd` and goto look-ups running at once, given-up ones that still hang
/// included (a dead drive never piles up threads); a further one is refused.
/// Those on this machine and those on servers are counted apart.
const CD_LOOKUPS: usize = 4;

/// Looks up where the path typed for `cd` leads (from a folder); a test can
/// replace it.
pub type CdLookup = Arc<dyn Fn(&Path, &Path) -> Result<cmdline::Reached, String> + Send + Sync>;

/// Checks of chosen folders (drives, and local folders for a remote panel)
/// that may be young (under `drive_slow_after`) at once; after that only the
/// latest choice waits. F11 pairs are counted apart, under the same limits.
const PLACE_CHECKS: usize = 4;
/// Folder checks alive at once, the old ones that still hang included (a dead
/// mount never piles up threads).
const PLACE_CHECKS_MAX: usize = 8;
/// Of those, the checks into one listed mount other than `/`: a dead one
/// leaves room for the others.
const PLACE_CHECKS_PER_MOUNT: usize = 2;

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

/// Saves visit changes into a config folder; `Err` is why it could not.
pub type VisitCommit =
    Arc<dyn Fn(&Path, &[crate::frecency::Change]) -> Result<(), String> + Send + Sync>;

/// Runs a job on a new thread of its own.
pub type ZoxSpawn = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// How long a folder has to stay shown to count as a visit.
const VISIT_DWELL_SECS: u64 = 3;
/// The most unsaved visit changes kept while writing keeps failing.
const VISIT_CARRY_MAX: usize = 500;
/// How many folders wait for zoxide's `add` at most.
const ZOXIDE_ADD_QUEUE: usize = 16;

/// A folder a panel shows and since when (unix seconds).
#[derive(Debug, Clone)]
struct VisitWatch {
    path: PathBuf,
    since: u64,
    counted: bool,
}

/// The open popup menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMenu {
    pub menu: Menu,
    kind: MenuKind,
}

impl OpenMenu {
    fn filters_by_typing(&self) -> bool {
        matches!(self.kind, MenuKind::Location { .. })
    }
}

/// The program chooser's title and its line for the system's own choice.
fn choose_program_title() -> &'static str {
    crate::i18n::t("연결 프로그램 선택", "Choose program")
}

fn system_choice() -> String {
    crate::i18n::t("시스템 기본 프로그램", "System default program").into()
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
const MENU_FOLLOW: usize = 15;
const MENU_COLUMNS: usize = 16;
const MENU_JUMP: usize = 17;
const MENU_DIRJUMP: usize = 18;
const MENU_JOBS: usize = 19;
const MENU_FAILURES: usize = 20;
const MENU_ALIASES: usize = 21;
const MENU_PALETTE: usize = 22;
const MENU_PURGE: usize = 23;
const MENU_PLACES: usize = 24;
const MENU_SUBSHELL: usize = 25;
/// The default of `App::palette_settle`.
const PALETTE_SETTLE: Duration = Duration::from_millis(700);
/// The default of `App::palette_paste_gap`.
const PALETTE_PASTE_GAP: Duration = Duration::from_millis(30);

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
    /// The row to put the cursor on afterwards: the name in a folder, the
    /// path below the searched folder in a list.
    key: OsString,
    /// What the user configured, for error messages.
    label: String,
    /// Downloaded copy of a remote file; removed when the run is over.
    temp: Option<tempfile::TempDir>,
}

/// What to do with a remote file once it is downloaded.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FetchPurpose {
    Edit,
    /// [`Edit`](Self::Edit) asked from the viewer of that file.
    ViewerEdit,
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

/// The editor on a downloaded copy, waiting for the terminal: a worker's
/// answer queued it, so it waits for the windows to close (see
/// [`App::has_pending_edit`]). Its own slot, so that an edit asked for by a
/// key meanwhile neither replaces it nor takes its copy.
struct WaitingEdit {
    ticket: u64,
    /// The viewer of the file asked for it: that viewer is not in the way.
    from_viewer: bool,
    job: EditJob,
    ctx: RemoteEditCtx,
}

/// The server said a file is not writable: the `sudoedit` question, waiting
/// for the windows to close.
struct WaitingAsk {
    ticket: u64,
    panel: usize,
    session: Arc<RemoteSession>,
    cwd: PathBuf,
    remote: PathBuf,
}

/// What a waiting note was said for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ticket {
    Login(u64),
    Ask(u64),
    Edit(u64),
    Run(u64),
}

/// The viewer's bit of `App::windows_in_the_way`.
const VIEWER_WINDOW: u32 = 1 << 1;

/// The name of the full screen view in the way, when nothing else is (see
/// `App::windows_in_the_way`).
fn view_name(windows: u32) -> Option<&'static str> {
    (windows == 1).then(|| crate::i18n::t("로그", "log"))
}

/// The bits of `windows_in_the_way` that are a filter being typed: in the log
/// follow, and in a tool window.
const TYPING_BITS: u32 = (1 << 8) | (1 << 9);

/// The bit of `windows_in_the_way` for the Git window's trust screen: its
/// Enter is an answer, so no question and no job window opens over it, and what
/// comes by itself (a login, a late editor) waits: the Enter is not for it.
const TRUST_BIT: u32 = 1 << 29;

/// The bit of `windows_in_the_way` for the panel shell with the keys: what is
/// typed there answers nothing.
const SHELL_BIT: u32 = 1 << 28;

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
    /// The command line; `None` opens the shell itself (HDIR-349).
    cmd: Option<String>,
    cwd: PathBuf,
    /// Set for a remote panel: the command runs there over `ssh -t`.
    session: Option<Arc<RemoteSession>>,
}

/// A system monitor waiting for the main loop to suspend the TUI.
#[derive(Default)]
struct MonitorJob {
    /// A change the user asked for (`sudo systemctl`): its failure is told.
    action: bool,
    /// Added to the program's environment (`SUDO_EDITOR`).
    env: Vec<(OsString, OsString)>,
    /// The panels are read again when it ends (an edit changed files).
    reload: bool,
    /// What runs: the monitor itself, or `ssh -t` to the server's.
    argv: Vec<OsString>,
    /// The local folder it starts in (a server's own folder is in `argv`).
    cwd: PathBuf,
    /// For the status line: the program or the server.
    label: String,
    /// What the status line says when it ended well (none: "System
    /// monitor closed").
    done: Option<String>,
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

/// The preview hook for a target: plain local files only (a remote or
/// archive entry gets the built-in preview, and nothing runs for it).
fn hook_for<'a>(
    hooks: &'a crate::preview_hook::PreviewHooks,
    target: &PreviewTarget,
) -> Option<&'a crate::preview_hook::Hook> {
    if target.session.is_some() || target.archive.is_some() {
        return None;
    }
    hooks.find(&target.path)
}

/// What the preview shows instead of reading `path`, when reading it would
/// download it (blocking: ask on a worker).
fn away_note(away: &crate::cloud::AwayPath, path: &std::path::Path) -> Option<Preview> {
    away(path).then(|| {
        // (looking at the entry itself could open it)
        let dir = crate::cloud::listed_away(path).map_or_else(|| path.is_dir(), |e| e.dir);
        Preview::Info(crate::cloud::not_downloaded_note(dir))
    })
}

/// Is this preview what stands for content that is not downloaded?
fn is_away_note(p: &Preview) -> bool {
    matches!(p, Preview::Info(m) if [false, true]
        .iter()
        .any(|&dir| *m == crate::cloud::not_downloaded_note(dir)))
}

/// One local preview read, on a worker: the hook's output when a rule
/// matches a plain file, else (or when the hook fails) the built-in read;
/// neither for what is not downloaded. The flag says the result is shown but
/// not cached: the hook failed, or the content may arrive without the size
/// or time of the file changing.
fn read_local(
    away: &crate::cloud::AwayPath,
    opened: &dyn Fn(&std::fs::Metadata) -> bool,
    runner: &PreviewRunner,
    hook: Option<&crate::preview_hook::Hook>,
    path: &std::path::Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> (Preview, bool) {
    if let Some(note) = away_note(away, path) {
        return (note, true);
    }
    match hook {
        // a folder named like a match is not run through the command
        Some(h) if std::fs::metadata(path).is_ok_and(|m| m.is_file()) => {
            // asked again of the opened file: the command opens it itself,
            // which nothing here can ask about
            let asks = crate::cloud::Asks {
                path: &|_| false,
                opened,
            };
            let now = crate::cloud::open_here(path, &asks);
            if matches!(now, Err(crate::cloud::Refused::NotDownloaded)) {
                return (
                    Preview::Info(crate::cloud::not_downloaded_note(false)),
                    true,
                );
            }
            drop(now);
            let r = crate::preview_hook::preview(h, path, cancel, || runner(path));
            (r.preview, r.failed)
        }
        _ => {
            let p = runner(path);
            // the read itself may find it gone to the cloud
            let keep_out = is_away_note(&p);
            (p, keep_out)
        }
    }
}

/// Which worker read a preview: a shown read or a read-ahead (never shown,
/// only cached), with the id its scheduler handed out.
#[derive(Debug, Clone, Copy)]
enum PreviewRead {
    Shown(u64),
    Ahead(u64),
}

/// A worker's answer: request id, target, result, the cache key it was read
/// under and which worker read it.
type PreviewDone = (u64, PreviewTarget, Preview, Option<CacheKey>, PreviewRead);

/// Dev-mode preview bookkeeping: debounce, latest-wins ids, last result.
pub struct PreviewState {
    /// Target under the cursor that the preview should show.
    wanted: Option<PreviewTarget>,
    wanted_at: Instant,
    /// A request for `wanted` has been started (or is done).
    requested: bool,
    /// Running workers, capped; a stuck one is not waited for. At the cap
    /// the newest wanted path waits for a slot.
    pub(crate) workers: Workers,
    /// Finished previews of local files, keyed by path + size + time.
    pub(crate) cache: PreviewCache,
    /// Reads the neighbours of the cursor while the screen is idle.
    pub(crate) preloader: Preloader,
    /// The cursor must have rested this long before a read-ahead starts
    /// (holding an arrow key must not read every file passed).
    pub ahead_delay: Duration,
    /// A local read running this long is given up (its slot freed).
    pub stuck_after: Duration,
    /// How far tests moved the clock of the stuck-read deadlines on, so that
    /// they need not wait for one (nor pass one because the computer is slow).
    #[cfg(test)]
    pub(crate) clock_ahead: Duration,
    /// The worker reading `wanted`, while it runs.
    wanted_worker: Option<u64>,
    /// The newest read whose answer was taken: an older one is out of date.
    answered: u64,
    /// Results with another id are stale and dropped.
    latest_id: u64,
    shown: Option<(PreviewTarget, Preview)>,
    tx: Sender<PreviewDone>,
    rx: Receiver<PreviewDone>,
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
            workers: Workers::new(preview_sched::MAX_WORKERS, preview_sched::MAX_ABANDONED),
            cache: PreviewCache::new(preview_sched::CACHE_ENTRIES, preview_sched::CACHE_BYTES),
            preloader: Preloader::default(),
            ahead_delay: Duration::from_millis(150),
            stuck_after: preview_sched::STUCK_AFTER,
            #[cfg(test)]
            clock_ahead: Duration::ZERO,
            wanted_worker: None,
            answered: 0,
            latest_id: 0,
            shown: None,
            tx,
            rx,
            cancel: Arc::default(),
        }
    }

    /// The time the stuck-read deadlines are measured by.
    fn now(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + self.clock_ahead;
        #[cfg(not(test))]
        Instant::now()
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
    /// The file is one of the panel's: the cursor goes back to it. (Another
    /// one, from the Git pane, may only have the name of one.)
    pub listed: bool,
}

/// Whether icons are on for `mode`: a front end's own answer for `auto`,
/// otherwise the terminal check.
fn resolve_icons_with(
    resolve: fn(crate::icons::IconMode) -> bool,
    auto: Option<bool>,
    mode: crate::icons::IconMode,
) -> bool {
    match (mode, auto) {
        (crate::icons::IconMode::Auto, Some(on)) => on,
        _ => resolve(mode),
    }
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
    /// Its waits for the Finder: a source it moved goes to the trash.
    pub finder: finder_glue::FinderWait,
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
        /// See [`tasks::Queue::blockers`]: what an earlier job that did not
        /// finish worked on, except those the user said yes about.
        blockers: tasks::Blockers,
    },
    /// The cleanup view's delete to the trash, checking each item again.
    Cleanup {
        job: cleanup_glue::CleanupJob,
        /// As for [`What::Trash`].
        blockers: tasks::Blockers,
    },
    /// Local delete for good: the exact items the user confirmed. It is put
    /// in the line only when nothing else runs or waits, and starts at once.
    Purge(DeleteSpec),
}

/// Where the job list's cursor is: on a job (it follows the job when rows
/// move) and, as a fallback, on a row.
#[derive(Debug, Clone, Copy)]
struct ListPos {
    id: Option<JobId>,
    row: usize,
}

/// A held key starts to repeat within this long of being pressed (X11: 660 ms,
/// others about 500)...
const REPEAT_DELAY: Duration = Duration::from_millis(750);
/// ...and then keeps coming with gaps shorter than this.
const REPEAT_GAP: Duration = Duration::from_millis(200);

/// The key that answered a job's question.
struct HeldAnswer {
    code: KeyCode,
    /// When it last arrived: the answer itself, or a repeat since.
    last: Instant,
    /// A repeat has been seen: the next one must follow closely.
    repeating: bool,
}

impl HeldAnswer {
    /// The same key came again: `None` when it was let go in between.
    fn again(self, now: Instant) -> Option<Self> {
        let gap = if self.repeating {
            REPEAT_GAP
        } else {
            REPEAT_DELAY
        };
        (now.saturating_duration_since(self.last) < gap).then_some(HeldAnswer {
            code: self.code,
            last: now,
            repeating: true,
        })
    }
}

/// What a key means to the job question on screen.
enum QuestionKey {
    /// Esc: the question waits, the job goes on waiting.
    Later,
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
/// `itemized`: that list holds even when something was left out, so only the
/// sources missing from it are held (see [`tasks::Meta::itemized`]).
fn ending(exact: bool, itemized: bool, paths: &[PathBuf], report: &OpReport) -> Ending {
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
        // nothing that waits may count on the copies
        OpOutcome::Done if report.not_on_disk => Ending {
            state: tasks::State::Partial,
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
            if !missing.is_empty() && (itemized || counted == 0) {
                Ending {
                    state: tasks::State::Partial,
                    undone: if counted > 0 { counted } else { missing.len() },
                    hold: missing,
                }
            } else if counted > 0 {
                // something was left behind and we cannot tell which source
                // it belonged to: every overlap is held
                Ending {
                    state: tasks::State::Partial,
                    hold: paths.to_vec(),
                    undone: counted,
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
                destructive: matches!(
                    kind,
                    tasks::Kind::Trash | tasks::Kind::Move | tasks::Kind::Purge
                ),
                exact: matches!(
                    what,
                    What::Local { .. } | What::Transfer { .. } | What::Purge { .. }
                ),
                selection: None,
                real: tasks::Real::Spelled,
                stopped_by: Default::default(),
                host: match &what {
                    What::Transfer { spec, .. } => spec.src.session().map(|s| s.name.clone()),
                    _ => None,
                },
                at: match &what {
                    What::Transfer { spec, .. } => spec
                        .src
                        .session()
                        .map(|s| (s.target.host.clone(), s.target.port)),
                    _ => None,
                },
                // not a transfer: rsync may list a file it failed on
                itemized: matches!(what, What::Local { .. } | What::Purge { .. }),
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
    /// The same for the files of a list, in many folders below `root`.
    MultiRenameIn {
        panel: usize,
        root: PathBuf,
        groups: Vec<crate::rename::Group>,
    },
    RemoteMkdir {
        panel: usize,
        parent: PathBuf,
        name: String,
        session: Arc<RemoteSession>,
    },
    NewFile {
        panel: usize,
        parent: PathBuf,
        name: String,
        session: Option<Arc<RemoteSession>>,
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
    /// Ask the server whether F4 may edit `remote` (HDIR-253).
    RemoteAccess {
        panel: usize,
        session: Arc<RemoteSession>,
        /// The panel's folder when F4 was pressed: the answer is dropped
        /// when it, the server or the cursor's file is not the same by then.
        cwd: PathBuf,
        remote: PathBuf,
    },
    /// Look a typed path up on the disk (Ctrl+G).
    LocalGoto {
        panel: usize,
        spot: goto_glue::Spot,
    },
    /// Resolve a remote `cd` on the server.
    RemoteCd {
        panel: usize,
        session: Arc<RemoteSession>,
        spot: goto_glue::Spot,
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

impl BgKind {
    /// Quitting under it could leave something half done (a rename, a
    /// delete, a restore); a listing or a reload loses nothing.
    fn changes_something(&self) -> bool {
        match self {
            BgKind::Trash
            | BgKind::Undo
            | BgKind::Mkdir { .. }
            | BgKind::Rename { .. }
            | BgKind::MultiRename { .. }
            | BgKind::MultiRenameIn { .. }
            | BgKind::RemoteMkdir { .. }
            | BgKind::NewFile { .. }
            | BgKind::RemoteRename { .. }
            | BgKind::RemoteDelete { .. }
            | BgKind::ThemeSave { .. }
            | BgKind::TrashRestore { .. }
            | BgKind::TrashPurge { .. } => true,
            BgKind::RemoteFetch { .. }
            | BgKind::RemoteAccess { .. }
            | BgKind::RemoteCd { .. }
            | BgKind::LocalGoto { .. }
            | BgKind::OpenOsTrash
            | BgKind::ConfigReload
            | BgKind::TrashList { .. } => false,
        }
    }
}

type TrashListing = Result<Vec<TrashEntry>, String>;

enum BgResult {
    Trash(TrackedDelete),
    TrashList(TrashListing),
    OpenOsTrash(Result<(), String>),
    Settings(Box<Settings>, bool),
    /// A reload of a config that can not be read or parsed.
    SettingsKept(config::Unread),
    ThemeSaved(Result<(), String>),
    /// Restore result, how many selected items had no known original
    /// location, plus the refreshed listing.
    TrashRestore(RestoreResult, usize, TrashListing),
    /// Purge result plus the refreshed listing.
    TrashPurge(PurgeReport, TrashListing),
    /// With what it took away, as the panels spell it.
    Undo(UndoApplied, Vec<PathBuf>),
    Mkdir(std::io::Result<PathBuf>),
    /// Its new path, and what it was then.
    Rename(std::io::Result<(PathBuf, crate::mark::Marks)>),
    MultiRename(Result<crate::mark::Marks, crate::rename::BatchError>),
    RemoteMkdir(Result<PathBuf, String>),
    NewFile(Result<PathBuf, String>),
    RemoteRename(Result<PathBuf, String>),
    RemoteDelete(Result<(), String>),
    RemoteFetch(Result<EditCopy, String>),
    /// Whether the server says the file may not be edited by this person.
    RemoteAccess(Result<bool, String>),
    RemoteCd(Result<remote_ops::Goto, String>),
    LocalGoto(Result<crate::goto::Landing, String>),
}

/// The F3 viewer's own load slot (independent of the shared [`BgTask`]).
/// Closing the viewer or starting another load drops the receiver, so a late
/// result of an abandoned load has nowhere to go.
struct ViewerLoad {
    /// What was read, and how many lines of the file come before it.
    rx: Receiver<(Preview, usize)>,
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

/// An action the panels' state refuses (an archive, a found-files list):
/// the info column does not offer it. The same two predicates the key
/// handler answers with, so they cannot drift.
fn third_refused(action: Action, arch: (bool, bool), list: (bool, bool)) -> bool {
    archive_block(action, arch.0, arch.1).is_some()
        || crate::feed::list_block(action, list.0, list.1).is_some()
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
            Move | Mkdir | NewFile | Rename | Delete | DeletePermanent | Edit | MultiRename
            | CompareDirs | CompareFiles | FindFiles | Undo | TrashView | Pack | ToggleExec
            | Chmod | Chown | MakeSymlink => Some(ArchiveBlock::ReadOnly),
            SystemMonitor | FileJump | DirJump | CommandLine | ConnectLeft | ConnectRight
            | Locations | OpenWith | Favorites | History | Tree | Hotlist1 | Hotlist2
            | Hotlist3 | Hotlist4 | Hotlist5 | Hotlist6 | Hotlist7 | Hotlist8 | Hotlist9
            | CopyPath | Checksum | CompareChecksum | OpenIde | OpenTerminal | Subshell
            | PanelShell | CopyPathMenu => Some(ArchiveBlock::Unsupported),
            Copy if other => Some(ArchiveBlock::ReadOnly),
            _ => None,
        };
    }
    if other {
        return match action {
            Copy | Move => Some(ArchiveBlock::ReadOnly),
            CompareDirs | CompareFiles | CompareChecksum => Some(ArchiveBlock::Unsupported),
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

/// What to say when the entry a search found is not in the folder's
/// listing. The listing may lack it for more reasons than that it is gone
/// (items that could not be read): a read error already on the panel is
/// the better answer and is kept.
fn not_in_list_note(name: &str, read_error: Option<&str>) -> Option<String> {
    if read_error.is_some() {
        return None;
    }
    Some(crate::tr!(
        "목록에 없음: {}",
        "Not in the list: {}",
        crate::search_view::clean(name)
    ))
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

/// Expand a leading `~` and resolve relative paths against `cwd`.
fn resolve_dest(input: &str, cwd: &std::path::Path) -> PathBuf {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let expanded = if input == "~" {
        home().unwrap_or_else(|| PathBuf::from(input))
    } else if let Some(rest) = input.strip_prefix("~/") {
        home().map_or_else(|| PathBuf::from(input), |h| h.join(rest))
    } else {
        PathBuf::from(input)
    };
    // spelled so that Win32 reads that very folder (`foo.` is not `foo`)
    crate::platform::exact(&if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    })
}

/// The lines of the dialog shown when a failed batch could not be put back
/// completely: what is left under which name, and what to do.
fn stranded_lines(cause: &str, stranded: &[(String, String)]) -> Vec<String> {
    const SHOWN: usize = 10;
    let clean = crate::search_view::clean;
    let mut lines = vec![
        clean(cause),
        String::new(),
        crate::i18n::t(
            "되돌리지 못한 파일 (지금 이름 → 원래 이름):",
            "Files left behind (name now → original name):",
        )
        .into(),
    ];
    for (now, was) in stranded.iter().take(SHOWN) {
        lines.push(clean(&format!("  {now} → {was}")));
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

/// What Esc does to a job's question, said in the question.
fn esc_answers_later() -> String {
    crate::i18n::t("나중에 답하기(Esc)", "Esc: answer later").into()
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
    message.push(esc_answers_later());
    // Default to Skip so a stray Enter never destroys data. The harmless
    // answers come first and the choice stops at the ends, so one or two
    // steps either way from the default never land on an overwrite.
    Dialog::choice_with_default(
        crate::i18n::t("덮어쓰기 확인", "Confirm overwrite"),
        message,
        // (the Korean ones name their letter: it is not their first character)
        [
            crate::i18n::t("건너뛰기(s)", "Skip"),
            crate::i18n::t("모두 건너뛰기", "Skip all"),
            crate::i18n::t("취소(c)", "Cancel"),
            crate::i18n::t("덮어쓰기(o)", "Overwrite"),
            crate::i18n::t("모두 덮어쓰기", "Overwrite all"),
        ]
        .map(String::from)
        .to_vec(),
        0,
    )
    .no_wrap()
}

/// Whether `aliases.toml` in `dir` holds exactly `store`.
fn aliases_toml_now(dir: &Path, store: &crate::aliases::AliasStore) -> bool {
    std::fs::read_to_string(crate::aliases::aliases_file(dir))
        .is_ok_and(|t| t == crate::aliases::aliases_toml(store))
}

/// What the aliases worker is asked to do.
struct AliasJob {
    dir: PathBuf,
    store: crate::aliases::AliasStore,
    /// Save `aliases.toml` too; else only refresh stale shell scripts.
    write: bool,
}

pub struct App {
    pub running: bool,
    pub panels: [Panel; 2],
    pub active: usize,
    pub status: Option<String>,
    pub shell: String,
    pub dialog: Option<(Dialog, PendingAction)>,
    /// A close request found another dialog or an input open and only said
    /// so; the next one (with no key in between, and over the same thing)
    /// quits. See [`App::request_quit`].
    close_again_quits: Option<CloseBlock>,
    /// What was being typed or asked when the quit question took its place;
    /// "no" brings it back.
    under_quit: Option<UnderQuit>,
    /// The key that brought it back: its repeats do nothing while it is held.
    held_no: Option<KeyCode>,
    /// The key that closed the pane beside the files: held, it must not go on
    /// to quit hdir (terminals that send a repeat as one more press).
    side_closer: Option<HeldAnswer>,
    /// The "Korean input is on" box (`app/hangul_glue.rs`).
    hangul_notice: Option<HangulNotice>,
    /// The window of the failure log (`app/faillog_glue.rs`).
    pub(crate) faillog: Option<crate::fail_view::FailPane>,
    /// Workers on the failure log alive, also of closed windows.
    faillog_threads: Arc<std::sync::atomic::AtomicUsize>,
    /// What ended badly, until it is read (`app/fail_glue.rs`).
    fail_box: crate::fail_box::FailBox,
    /// The undo that runs only answers that it cannot be done.
    undo_refused: bool,
    /// Programs that did not start, noted by the threads that start them.
    launch_failures: Arc<std::sync::Mutex<Vec<Failure>>>,
    pub(crate) failure_log: crate::failure_log::Writer,
    /// Every item the running permission change could not do.
    perm_failed: Arc<std::sync::Mutex<Vec<String>>>,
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
    /// Managed command aliases (`aliases.toml`, exported to `aliases.{sh,fish,ps1}`).
    pub aliases: crate::aliases::AliasStore,
    /// The aliases popup (Alt+A).
    pub alias_view: Option<crate::alias_view::AliasView>,
    /// The one worker that writes the aliases, in order (started on first use).
    alias_saver: Option<Sender<AliasJob>>,
    /// The text of `aliases.toml` this process last loaded or wrote (`None`:
    /// no file). A file that differs was written by another hdir window.
    alias_known: Arc<std::sync::Mutex<Option<String>>>,
    /// When the form last saved an alias: the keys of a paste that follow
    /// belong to nobody (see `alias_paste_drops`).
    alias_saved_at: Option<Instant>,
    /// Queue the refresh of stale shell scripts when the config is read
    /// (tests turn it off to queue it themselves).
    pub alias_regen_at_start: bool,
    /// Aliases saves sent but not written yet.
    alias_pending: Arc<std::sync::atomic::AtomicUsize>,
    /// `aliases.toml` was unreadable at start: keep a copy before the first
    /// save replaces it.
    alias_backup: Arc<std::sync::atomic::AtomicBool>,
    /// The job the open conflict / big-extraction question is about.
    ask_job: Option<JobId>,
    /// Quit was confirmed: no job starts any more.
    quitting: bool,
    /// `--cwd-file` was given: the end waits for it to be written.
    pub(crate) writes_cwd_file: bool,
    /// The quit question opened by a plain letter over a job question:
    /// until then every key but Esc/n is taken for typing and restarts it.
    quit_guard: Option<Instant>,
    /// Esc just closed the quit question: a held Esc must not go on to stop
    /// the job (slides while Esc keeps coming, any other key ends it).
    esc_guard: Option<Instant>,
    /// Failures that came in after the quit (a delete in the exit wait),
    /// printed once by `quit_jobs`.
    quit_problems: Vec<String>,
    /// Paths of jobs being resolved on worker threads.
    resolving: Vec<(JobId, Receiver<tasks::Real>)>,
    /// A question that opened by itself ignores keys for this long.
    pub ask_guard: Duration,
    /// A job this old opens its window by itself (`None`: never).
    pub job_window_after: Option<Duration>,
    /// The job window and the lines of the jobs (`app/jobwin_glue.rs`).
    jobwin: jobwin_glue::State,
    /// A quit or an update refused while jobs run (`app/quit_glue.rs`).
    quit_block: quit_glue::State,
    /// How often [`App::note_return`] was called.
    #[cfg(test)]
    pub(crate) returns: usize,
    /// Test hook: called after every chunk a local copy writes.
    #[cfg(test)]
    copy_hook: Option<crate::job::ChunkHook>,
    ask_ignore_until: Option<Instant>,
    /// Enter is not heard before this: a letter has just moved the choice.
    /// Unlike the guard above, nothing pushes it back.
    ask_enter_after: Option<Instant>,
    /// A question nobody asked for opens by itself once no key has come for
    /// this long on a calm screen (`None`: never).
    pub ask_idle: Option<Duration>,
    /// When the last key, paste or click came (by `mono`).
    last_input: Option<Instant>,
    /// The user sent the waiting question away with a key that is not for
    /// it, after its guard: it does not open by itself again.
    ask_put_aside: bool,
    /// The question on screen, to put it back to waiting.
    ask_open: Option<Asked>,
    /// The key that gave the last answer (a held key repeats it).
    ask_held: Option<HeldAnswer>,
    /// The key being handled is that one, too soon to be a new decision.
    ask_repeat: bool,
    /// The question on screen was asked for (the job list), not opened by itself.
    ask_by_user: bool,
    /// The job whose question came after a pause, not asked for: letters only
    /// move the choice in it and in the ones that follow.
    ask_unasked: Option<JobId>,
    /// Rename failures to show once nothing else has the keyboard.
    stranded_waiting: Vec<(String, Vec<(String, String)>)>,
    /// The job whose question was answered last, and when: a key held down
    /// since then answers no other question of it.
    ask_answered: Option<(JobId, Instant)>,
    /// The monotonic clock the guard uses; tests replace it.
    pub mono: fn() -> Instant,
    /// The last Enter on an ended log of a tool window.
    tool_log_enter: Option<Instant>,
    /// The key list of a held modifier (HDIR-244).
    pub hints: crate::key_hints::Hints,
    /// The leader menu while it is open (HDIR-247): where in the tree, and
    /// which context's menu.
    pub leader: Option<(Context, crate::leader::Nav)>,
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
    mouse: mouse_glue::Mouse,
    page_height: usize,
    /// Computes the git badges of the folders shown, off the UI thread
    /// (`None` = nothing is computed; tests start without one).
    fetcher: Option<crate::fetcher::Fetcher<crate::gitstat::Badge>>,
    /// Quick View: the other panel's area shows the cursor entry's preview
    /// (Classic layout, this run only).
    pub quick_view: bool,
    /// One panel or two, as the menu last said; this run only.
    panel_count: crate::panels_layout::Override,
    /// The info column toggle of this run (`ThirdColumn`): `None` follows
    /// `[ui] third_column`.
    third_override: Option<bool>,
    /// Width of the last drawn screen; Quick View needs room for two halves.
    term_width: u16,
    term_height: u16,
    /// The identities recorded for the open permanent-delete dialog, while
    /// and after a worker takes them (None: no such dialog).
    perm_records: Option<PermRecords>,
    /// What `mono` is measured from for the settle time of red questions
    /// (tests move both).
    pub mono_epoch: Instant,
    /// The key being handled was read together with others (a paste).
    pub burst: bool,
    /// Called by that worker before it starts (tests hold it back).
    pub perm_record_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Called by the permanent delete's worker before each item (tests hold
    /// it back to look at the app while it runs).
    pub perm_delete_hook: Option<crate::job::ChunkHook>,
    /// Effective theme for the current mode (after any color-depth fallback).
    pub theme: Theme,
    pub mode: Mode,
    /// Directory holding `config.toml` and `themes/`; `None` = defaults only.
    pub config_dir: Option<PathBuf>,
    /// What of the start's files has not been read yet.
    start: start_glue::Start,
    /// Config-derived state (keymap, themes, assoc, warnings).
    pub settings: Settings,
    /// Whether the lists show file icons: the `icons` setting resolved.
    icons_on: bool,
    /// Named in front of the Classic F-key bar; none until
    /// [`App::enable_host_info`], so tests look the same on every computer.
    pub(crate) host: Option<crate::host_name::Host>,
    /// Owner names for the bottom bar, none asked for until then either.
    pub(crate) owners: crate::host_name::Owners,
    /// Resolves the setting; the real terminal check, a stub in tests.
    icons_resolve: fn(crate::icons::IconMode) -> bool,
    /// What `auto` means when the front end knows its font (see
    /// [`App::set_auto_icons`]); `None` = ask `icons_resolve`.
    icons_auto: Option<bool>,
    /// Terminal supports 24-bit color; otherwise themes are mapped to 256.
    truecolor: bool,
    /// A full-screen text page (help, key settings, warnings) over the panels.
    pub screen: Option<TextScreen>,
    /// `($VISUAL, $EDITOR)` as read at startup; tests inject values.
    pub editor_vars: (Option<String>, Option<String>),
    /// Runs the editor argv; tests may swap in a fake.
    pub editor_runner: EditorRunner,
    pending_edit: Option<EditJob>,
    /// The rename an undo in flight takes back, `(old, new)` path.
    undone_rename: Option<(PathBuf, PathBuf)>,
    /// The entries below the one that is being undone: the worker has them, to
    /// look at what it made anew.
    undo_older: Option<Arc<std::sync::Mutex<UndoStack>>>,
    /// What the running undo takes away ([`UndoOp::takes_away`]).
    undone_gone: (Option<String>, Vec<PathBuf>),
    /// The downloaded copy behind `pending_edit` when the file is remote.
    waiting_edit: Option<WaitingEdit>,
    /// A program on a downloaded copy, waiting the same way, with its ticket.
    waiting_run: Option<(u64, RunJob)>,
    waiting_ask: Option<WaitingAsk>,
    /// What the waiting edit or program with this ticket took the place of.
    waiting_instead: Option<(Ticket, String)>,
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
    /// Whether reading a path would download it: asked (on the worker)
    /// before every read the user did not ask for.
    pub away: crate::cloud::AwayPath,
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
    /// The log follow pane (`tail -f`): the other panel's half, or the whole
    /// screen. Read-only, so quitting never asks because of it.
    pub follow: Option<FollowPane>,
    /// The disk usage window. It and the follow pane are never open
    /// together.
    pub du: Option<DuPane>,
    /// The system monitor window (Alt+M).
    pub monitor: Option<MonitorPane>,
    /// The tab it had last (a new pane opens on it).
    pub monitor_tab: monitor_view::Tab,
    /// The size each tool window was left in.
    tool_sizes: crate::toolwin::Sizes,
    /// How many keys of the leader menu's way to the jobs a tool window has
    /// had (`None`: none under way).
    tool_lead: Option<usize>,
    /// The panel load a jump out of a tool window (disk usage, the monitor)
    /// started: that window closes when it has arrived.
    window_jump: Option<(crate::toolwin::Kind, u64)>,
    /// The Docker containers window, with the logs of one of its containers
    /// when they are open.
    pub docker: Option<DockerPane>,
    /// How this computer's docker is reached; tests put a fake here (a test
    /// build starts with one that has no docker). `None`: the real CLI.
    pub docker_local: Option<Arc<dyn crate::docker_run::Transport>>,
    /// The systemd services window (units, journal, start / stop /
    /// restart).
    pub services: Option<ServicesPane>,
    /// The installed packages window.
    pub packages: Option<PackagesPane>,
    /// How this computer's package manager is reached; tests put a fake here
    /// (a test build starts with one that has none). `None`: the real ones.
    pub packages_local: Option<Arc<dyn crate::packages_run::Runner>>,
    /// Held once by each list reader (packages, Docker, services, a
    /// server's monitor) still alive, and once by an open services window or
    /// server's monitor, for the readers it starts later. The windows are
    /// dropped before the count is read.
    list_readers: Arc<()>,
    /// The longest quitting waits for those readers. A test sets its own, so
    /// that what it asserts does not race a loaded machine.
    reader_stop: Duration,
    /// The scheduled jobs window, and its add or edit form over the screen.
    pub cron: Option<CronPane>,
    cron_form: Option<CronForm>,
    /// Writes whose pane was closed before they ended: still to be told.
    cron_orphans: Vec<crate::cron_view::PendingWrite>,
    /// How this computer's systemd is reached; tests put a fake here (a test
    /// build starts with one that has none). `None`: the real CLI.
    pub services_local: Option<Arc<dyn crate::services_run::Transport>>,
    /// This computer's cron (`None`: the real `crontab`), and where replaced
    /// crontabs are kept.
    pub cron_local: Option<Arc<dyn crate::cron_run::Runner>>,
    pub cron_backups: Option<PathBuf>,
    /// The Git pane, in the inactive panel's half.
    pub git: Option<GitPane>,
    /// What it reads repositories with (`None`: the real git, not used yet).
    pub git_reader: Option<Arc<crate::git_run::Reader>>,
    /// What it changes them with (`None`: likewise).
    pub git_writer: Option<Arc<crate::git_do::Writer>>,
    /// The change under way: the pane may be closed.
    git_write: git_write_glue::Writing,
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
    /// The new version check (HDIR-268); `None` until real start-up turns
    /// it on ([`App::enable_update_check`]), so tests never have one.
    update: Option<Box<update_glue::Updates>>,
    /// Update commands waiting for the terminal.
    pending_update: Option<update_glue::UpdateJob>,
    /// Commands on packages for the terminal (HDIR-340).
    pending_packages: Option<packages_glue::PackagesJob>,
    /// The last dropped key of a paste into the package search.
    packages_pasted: Option<Instant>,
    /// The last key of the packages window (see `packages_glue::LastKey`).
    packages_last_key: Option<packages_glue::LastKey>,
    /// Key presses so far: a question that arrives late does not open under
    /// someone who went on typing.
    keys_seen: u64,
    /// The open `:` command line.
    pub cmdline: Option<CmdLine>,
    /// The open quick-filter input (it edits the active panel's filter).
    pub filter_input: Option<FilterInput>,
    pub cmd_history: History,
    /// Tab in the command line.
    pub complete: complete_glue::Completion,
    pending_shell: Option<ShellJob>,
    /// A system monitor (btop, htop, top) waits for the terminal.
    pending_monitor: Option<MonitorJob>,
    /// What the local launch looks at: the platform and the programs found.
    monitor_env: crate::sysmon::Env,
    /// Shell used for `-c` commands (`$SHELL`, else `/bin/sh`).
    pub shell_path: OsString,
    /// Target of a bare `cd` / `cd ~`.
    pub home_dir: Option<PathBuf>,
    /// Folders a permanent delete refuses (tests put their own here).
    pub system_dirs: Vec<PathBuf>,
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
    /// OSC 52 sequences waiting for the main loop to write between frames.
    osc_out: std::collections::VecDeque<Vec<u8>>,
    /// An OS clipboard command is running: one at a time, so a held key
    /// cannot pile up processes and the newest copy is never overtaken.
    clip_busy: Arc<AtomicBool>,
    clip_osc_rx: Receiver<(Vec<u8>, usize)>,
    clip_osc_tx: Sender<(Vec<u8>, usize)>,
    spawn_rx: Receiver<String>,
    pack: Option<PackJob>,
    perm: Option<PermJob>,
    /// When the last [`App::finish_jobs`] was to give up.
    #[cfg(test)]
    finish_by: Option<Instant>,
    /// Panels to read again after a permission change, once a folder that is
    /// being opened there is in (reading at once would cancel that).
    perm_reload: [bool; 2],
    checksum: Option<ChecksumJob>,
    /// Finished checksums waiting for the panels to be free, oldest first.
    pending_checksum: VecDeque<(Dialog, PendingAction, Option<String>)>,
    /// Runs ssh; tests inject a fake.
    pub cmd: Arc<dyn Cmd>,
    /// ssh ControlPath template (`cm-%C` inside a private directory).
    pub control_path: PathBuf,
    /// Hosts from `~/.ssh/config`, merged with `[[servers]]` for the picker.
    pub ssh_hosts: Vec<SshHost>,
    /// `~/.ssh/config` to read in `configure`.
    pub ssh_config_path: Option<PathBuf>,
    /// Drive roots offered in the location menu (Windows; empty elsewhere).
    /// The drives as last read.
    pub drives: Vec<crate::drives::Drive>,
    places: location_glue::Places,
    /// The server form and its worker (HDIR-307).
    pub(crate) server_ui: server_glue::ServerUi,
    pub drive_source: crate::drives::Source,
    pub drive_slow_after: Duration,
    /// Per panel: the local directory to return to with `:local`.
    local_cwds: [Option<PathBuf>; 2],
    /// Per panel: generation of the connect attempt in flight.
    connecting: [Option<u64>; 2],
    /// The server that attempt is for.
    connect_to: [Option<SshTarget>; 2],
    /// The check of the front failure box, while it runs.
    netcheck: Option<crate::netcheck::Check>,
    net: Arc<dyn crate::netcheck::Net>,
    connect_gen: u64,
    /// The `cancel` of the last attempt of each panel.
    connect_cancel: [Arc<AtomicBool>; 2],
    connect_tx: Sender<ConnectMsg>,
    connect_rx: Receiver<ConnectMsg>,
    /// Connects that need the terminal for ssh's prompts, in request order.
    pending_master: VecDeque<ConnectJob>,
    /// Logins are made without asking anything ([`App::log_in_without_a_terminal`]).
    batch_login: bool,
    /// Language detected at startup; used when the config has no `lang`.
    pub base_lang: crate::i18n::Lang,
    /// Favorite folders (`favorites.toml`).
    pub favorites: crate::places::Hotlist,
    /// Local folders visited in this run.
    pub(crate) history: crate::places::History,
    /// The open directory tree (Alt+F10).
    pub tree: Option<crate::tree::TreeView>,
    /// The results of a file search (Alt+F7), full screen.
    pub search: Option<crate::search_view::SearchView>,
    /// Regex and case for the next search (Alt+R / Alt+C on the results).
    pub search_flags: crate::search::Flags,
    /// The jump to a file below the folder (Ctrl+P), full screen.
    pub jump: Option<crate::jump_view::JumpView>,
    /// The command palette (Ctrl+E), a popup.
    pub palette: Option<crate::palette::Palette>,
    /// What the palette ran lately, newest first (this run only).
    palette_recent: Vec<Action>,
    /// How long an Enter is dropped after the palette ran a command,
    /// counted from the run and from each Enter dropped.
    pub palette_settle: Duration,
    /// Until then an Enter is dropped; any other key ends it.
    palette_guard_until: Option<Instant>,
    /// The panels as they were when the palette opened.
    palette_at: Option<PanelsAt>,
    /// When the palette last ran a command.
    palette_ran_at: Option<Instant>,
    /// A `y` this soon after the run was pasted, not typed.
    pub palette_paste_gap: Duration,
    /// The jump to a favorite or often-visited folder (Alt+Z), a popup.
    pub dir_jump: Option<crate::dirjump_view::DirJumpView>,
    /// hdir's own record of the folders visited (frecency), saved in
    /// `visits.toml`.
    pub(crate) visits: crate::frecency::Frecency,
    /// Per panel: the folder being watched and since when (unix seconds):
    /// it counts as a visit once the user stayed [`VISIT_DWELL_SECS`].
    visit_watch: [Option<VisitWatch>; 2],
    /// A folder chosen from the popup: counted as soon as the panel is there.
    visit_now: Option<(usize, PathBuf)>,
    /// The one worker that writes visits, in order (started on first use).
    visit_saver: Option<Sender<Vec<crate::frecency::Change>>>,
    visit_pending: Arc<std::sync::atomic::AtomicUsize>,
    /// The last write of visits failed (the changes wait for the next try).
    visit_failed: Arc<AtomicBool>,
    /// Writes the visits to the file (tests put another in).
    pub visit_commit: VisitCommit,
    /// Starts the thread that asks zoxide (tests put another in).
    pub zox_spawn: ZoxSpawn,
    /// zoxide (the real one is set by `main`; tests keep the disabled one).
    pub zoxide: Arc<dyn crate::zoxide::Runner>,
    zox_tx: Sender<Result<Vec<crate::zoxide::Row>, crate::zoxide::Failure>>,
    zox_rx: Receiver<Result<Vec<crate::zoxide::Row>, crate::zoxide::Failure>>,
    /// A zoxide query is running (at most one).
    zox_inflight: bool,
    /// The worker that tells zoxide about folders (when the option is on).
    zox_add_tx: Option<mpsc::SyncSender<PathBuf>>,
    /// Folders sent to that worker that `add` has not finished with.
    zox_add_pending: Arc<std::sync::atomic::AtomicUsize>,
    /// The panel whose next load was asked to land on a found file: it says
    /// so when the file is not in the listing.
    report_missing: Option<usize>,
    /// Ctrl+G turned hidden files on for the panel: the id of the load it
    /// started, whose failure turns them off again.
    goto_hidden: [Option<u64>; 2],
    /// The load of each panel that is a move asked again after a reconnect:
    /// if it fails, the folder shown is read again.
    asked_again: [Option<u64>; 2],
    /// The side-by-side file compare (Ctrl+K), full screen.
    pub compare: Option<crate::compare_view::CompareView>,
    /// The folder compare (Ctrl+Y), full screen.
    pub dircmp: Option<crate::dircmp_view::DirCmpView>,
    /// The cleanup view (HDIR-255), over the panels.
    pub cleanup: Option<crate::cleanup_view::CleanupView>,
    /// The Downloads folder to clean up. Asked on the scan's worker.
    pub downloads_dir: cleanup_glue::Folder,
    /// The folder the open cleanup view reads, to read it again.
    cleanup_folder: Option<cleanup_glue::Folder>,
    cleanup_delete: Option<cleanup_glue::CleanupDelete>,
    /// The move to the trash that runs, as far as the Finder is waited for.
    finder: Option<finder_glue::FinderRun>,
    /// The shell in the other panel's place, shown or hidden (HDIR-401).
    shell_pane: Option<shell_glue::ShellPane>,
    /// Those of other places (this computer, servers), hidden (HDIR-406).
    shells_behind: Vec<shell_glue::ShellPane>,
    /// How it is started; tests put a stand-in here.
    shell_start: Arc<shell_glue::Starter>,
    /// The window's paste: how the clipboard is read (tests put a stand-in
    /// here), and the text that is on its way.
    clip_reader: Arc<shell_glue::ClipReader>,
    clip_read: Option<(Instant, Receiver<Result<String, String>>)>,
    /// Shells told to end: hdir waits for that before it leaves.
    shells_ending: Vec<(Instant, Box<dyn crate::shellpane::pty::Pty>)>,
    /// Work of a front end without a terminal.
    work_box: Option<box_glue::WorkBox>,
    /// It has just closed: a key may still be held.
    box_left: bool,
    cleanup_rescan: bool,
    /// Per panel: the load that goes up from a folder a job of hdir's took
    /// away, and what vanished there (see [`App::follow_removed`]).
    leaving: [Option<(u64, crate::panel::Vanished)>; 2],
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
    /// How long a fuzzy whole-disk search gathers hits before the cursor
    /// lands on the best of them.
    pub tree_find_gather: Duration,
    /// Most matches a whole-disk search keeps.
    pub tree_find_cap: usize,
    /// Each panel's folder as last recorded in `history`.
    seen: [Option<PathBuf>; 2],
    /// The one worker that reads and writes the favorites file, in order
    /// (started on first use).
    fav_saver: Option<Sender<fav_glue::FavJob>>,
    /// What it read, and the latest of that not taken in yet.
    fav_reply: Sender<fav_glue::FavReply>,
    fav_replies: Receiver<fav_glue::FavReply>,
    fav_incoming: Option<fav_glue::FavReply>,
    /// Counts the saves: an older answer is dropped.
    fav_seq: u64,
    /// The list as last sent or read: a save writes what changed since.
    fav_synced: crate::places::Hotlist,
    /// Renames and moves not sent to the worker yet.
    fav_moves: Vec<crate::favsync::Moves>,
    /// Favorites saves sent but not written yet.
    fav_pending: Arc<std::sync::atomic::AtomicUsize>,
    /// The last favorites save failed: said when hdir ends.
    fav_unsaved: Arc<std::sync::atomic::AtomicBool>,
    /// The last favorites save failed for want of the lock: worth one more
    /// try, with a longer wait, before hdir ends.
    fav_locked_out: Arc<std::sync::atomic::AtomicBool>,
    /// That one more try has been made: once for the whole end, not for
    /// each of its waits.
    fav_retried: bool,
    /// The favorites list on screen is of this one: redrawn once no dialog is
    /// over it.
    fav_stale: Option<crate::places::Hotlist>,
    /// A look at the file was asked for before its first read was in.
    fav_check_wanted: bool,
    /// `favorites.toml` was not there: one that is there at a save and
    /// that hdir did not write is somebody else's (or its drive came back)
    /// and is copied aside.
    fav_absent: Arc<std::sync::atomic::AtomicBool>,
    /// Answers about local folders chosen for a remote panel: listable?
    place_tx: Sender<(PathBuf, bool)>,
    place_rx: Receiver<(PathBuf, bool)>,
    /// The folders being asked about, and the latest choice: the only one
    /// that is acted on.
    place_asked: Vec<(PathBuf, Instant)>,
    place_wanted: Option<PlaceChoice>,
    pub place_check: PlaceCheck,
    pub cd_lookup: CdLookup,
    pub cd_wait: Duration,
    /// Starts the thread of a `cd` look-up.
    pub cd_spawn: ZoxSpawn,
    /// The `cd` still looking its path up, if any: until the user does
    /// something else.
    cd_pending: Option<goto_glue::CdPending>,
    /// What each panel was like when its ssh connection was asked for.
    connect_from: [Option<goto_glue::ConnectFrom>; 2],
    /// `cd` look-up threads alive, counted by a [`WalkerGuard`] each.
    cd_running: Arc<std::sync::atomic::AtomicUsize>,
    /// Server look-ups alive, counted apart: a dead server must not stop
    /// going about on this machine.
    remote_running: Arc<std::sync::atomic::AtomicUsize>,
    /// What the waiting note was last said for, and the windows that were in
    /// the way then.
    waiting_said: Option<(Ticket, u32)>,
    /// Throws away what was typed ahead, before a password prompt, editor or
    /// program that starts long after its key.
    pub discard_input: Arc<dyn Fn() + Send + Sync>,
    /// Was hdir, or what has its terminal, asked to end?
    pub interrupted: fn() -> bool,
    /// Answers about a hotlist pair: (request id, left listable, right
    /// listable). Only the latest request (`pair_wanted`) is acted on.
    pair_tx: Sender<PairAnswer>,
    pair_rx: Receiver<PairAnswer>,
    pair_wanted: Option<PairChoice>,
    pair_seq: u64,
    /// Pair checks started and not answered yet.
    pair_running: Vec<(u64, Instant, [PathBuf; 2])>,
    /// The time source of the Classic clock (fixed in tests).
    pub clock: fn() -> std::time::SystemTime,
    /// Minute (since the epoch) the clock last showed.
    drawn_minute: Option<i64>,
    /// The start screen asked for at startup; `configure` decides.
    splash_wanted: bool,
    /// The start screen while it is up.
    splash: Option<crate::splash::State>,
    /// Watches the local folders the panels show (`auto_refresh`). Off until
    /// [`App::enable_auto_refresh`]; tests inject a fake.
    pub watch: crate::watch::WatchState,
    /// Going back to the last place (HDIR-215).
    pub restore: crate::restore::Session,
}

/// A prompt answered after its panels moved (a connect or a load landed).
fn panels_changed_msg() -> &'static str {
    crate::i18n::t("패널이 바뀌어 작업을 취소함", "Panels changed, cancelled")
}

/// What was in the way of a close request, and whether quitting would have
/// cut work short (the message says which of the two comes next).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CloseBlock {
    jobs: bool,
    dialog: Option<std::mem::Discriminant<PendingAction>>,
    /// The job whose question it is.
    asking: Option<JobId>,
    cmdline: bool,
    filter: bool,
}

/// The input the quit question covers (see [`App::request_quit`]).
struct UnderQuit {
    dialog: Option<(Dialog, PendingAction)>,
    cmdline: Option<CmdLine>,
    filter: Option<FilterInput>,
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

/// The identity of the list of found files a panel shows, if it shows one.
fn list_id(p: &Panel) -> Option<usize> {
    match &p.location {
        Location::List(s) => Some(s.id as usize),
        _ => None,
    }
}

/// Select the names of `sel` in `panel` again, except those in `done`: only
/// in the list or the plain folder they were selected in, nothing else
/// being selected, and only what the listing still has.
fn restore_selection(panel: &mut Panel, sel: tasks::SelectionBack, done: &[PathBuf]) {
    if list_id(panel) != sel.list || !panel.selected.is_empty() {
        return;
    }
    let finished: std::collections::HashSet<&OsStr> =
        done.iter().filter_map(|p| p.file_name()).collect();
    // the rows shown, as `prune_selection` has it: a filter's hidden ones
    // are not selected behind its back
    let shown = if panel.is_editing_filter() {
        &panel.all
    } else {
        &panel.entries
    };
    let present: std::collections::HashSet<&OsStr> =
        shown.iter().map(|e| e.os_name.as_os_str()).collect();
    // one spelling for both sides (Windows: some paths have a `\\?\`)
    let done_set: std::collections::HashSet<PathBuf> = done
        .iter()
        .map(|p| crate::platform::shown_path(p))
        .collect();
    for n in sel.names {
        // a list's names are paths: done when it or a folder above it is
        let is_done = if sel.list.is_some() {
            crate::platform::shown_path(&sel.cwd.join(&n))
                .ancestors()
                .any(|a| done_set.contains(a))
        } else {
            finished.contains(n.as_os_str())
        };
        if !is_done && present.contains(n.as_os_str()) {
            panel.selected.insert(n);
        }
    }
}

/// Which panel was active and where each one was (server and folder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanelsAt {
    active: usize,
    at: [(Option<usize>, PathBuf); 2],
    /// The list of found files each panel shows (by identity), if any: a
    /// list and the folder it was searched are not the same place.
    lists: [Option<usize>; 2],
}

impl Default for App {
    fn default() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::new(cwd.clone(), cwd)
    }
}

/// The lines to print about a job that ended while hdir was quitting, safe
/// for a terminal (they hold file names and server messages), and whether it
/// counts as fine: a cancelled job and mere notes do.
fn quit_report(report: &OpReport, kind: JobKind) -> (Vec<String>, bool) {
    let mut lines = Vec::new();
    let mut clean = true;
    // a delete says how far it got: nothing brings the deleted items back
    if kind == JobKind::Delete {
        lines.push(delete_summary(report));
        clean = !matches!(report.outcome, OpOutcome::Failed(_))
            && report.partial == 0
            && crate::job::delete_counts(report).1 == 0;
    }
    // some sources are still where they were
    if kind == JobKind::Move && report.partial > 0 {
        clean = false;
    }
    if let OpOutcome::Failed(msg) = &report.outcome {
        clean = false;
        lines.push(crate::tr!(
            "파일 작업 오류: {msg}",
            "file job failed: {msg}"
        ));
    }
    lines.extend(report.warnings.iter().cloned());
    if report.not_on_disk {
        clean = false;
        lines.push(crate::job::not_on_disk_note().to_string());
    }
    for l in &mut lines {
        *l = crate::compare_view::sanitize(l);
    }
    (lines, clean)
}

/// What to say to a `:ssh` line that is not understood.
fn ssh_line_error(e: SshLineError) -> String {
    let clean = crate::search_view::clean;
    match e {
        SshLineError::Usage => crate::i18n::t(
            "사용법: ssh [-p 포트] [-l 사용자] 호스트[:경로]",
            "Usage: ssh [-p port] [-l user] host[:path]",
        )
        .into(),
        SshLineError::Port(p) => {
            let p = clean(&p);
            crate::tr!(
                "ssh: 포트는 1~65535: '{p}'",
                "ssh: a port is 1-65535: '{p}'"
            )
        }
        SshLineError::Option(o) => {
            let o = clean(&o);
            crate::tr!(
                "ssh: {o}는 받지 않음 (-p, -l만) · ~/.ssh/config에 적으면 적용됨",
                "ssh: {o} is not taken (only -p, -l) · put it in ~/.ssh/config"
            )
        }
    }
}

impl App {
    pub fn new(left: PathBuf, right: PathBuf) -> Self {
        Self::with_trash(left, right, trash::system_store())
    }

    pub fn with_trash(left: PathBuf, right: PathBuf, trash: Arc<dyn TrashBackend>) -> Self {
        let (spawn_tx, spawn_rx) = mpsc::channel();
        let (fav_reply, fav_replies) = mpsc::channel();
        let (clip_osc_tx, clip_osc_rx) = mpsc::channel();
        let (zox_tx, zox_rx) = mpsc::channel();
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
            close_again_quits: None,
            under_quit: None,
            held_no: None,
            side_closer: None,
            hangul_notice: None,
            fail_box: Default::default(),
            faillog: None,
            faillog_threads: Default::default(),
            launch_failures: Default::default(),
            failure_log: Default::default(),
            undo_refused: false,
            perm_failed: Default::default(),
            job: None,
            task: None,
            queue: tasks::Queue::new(),
            task_job: None,
            job_list: None,
            aliases: crate::aliases::AliasStore::default(),
            alias_view: None,
            alias_saver: None,
            alias_known: Arc::new(std::sync::Mutex::new(None)),
            alias_saved_at: None,
            alias_regen_at_start: true,
            alias_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            alias_backup: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            ask_job: None,
            quitting: false,
            writes_cwd_file: false,
            quit_guard: None,
            esc_guard: None,
            quit_problems: Vec::new(),
            resolving: Vec::new(),
            ask_guard: Duration::ZERO,
            job_window_after: None,
            jobwin: Default::default(),
            quit_block: Default::default(),
            #[cfg(test)]
            returns: 0,
            #[cfg(test)]
            copy_hook: None,
            ask_ignore_until: None,
            ask_enter_after: None,
            ask_idle: None,
            last_input: None,
            ask_put_aside: false,
            ask_unasked: None,
            ask_open: None,
            ask_held: None,
            ask_repeat: false,
            ask_by_user: false,
            stranded_waiting: Vec::new(),
            ask_answered: None,
            mono: Instant::now,
            tool_log_enter: None,
            hints: crate::key_hints::Hints::default(),
            leader: None,
            ask_fresh: None,
            ask_wanted: None,
            pending_conflict: None,
            trash,
            trash_views: [None, None],
            undo_runner: Arc::new(move |op| UndoStack::apply_with_store(op, &*undo_store)),
            undo: UndoStack::default(),
            loader: Loader::default(),
            next_load_id: 0,
            mouse: Default::default(),
            page_height: 1,
            fetcher: if cfg!(test) {
                None
            } else {
                Some(crate::fetcher::Fetcher::new(crate::gitstat::provider()))
            },
            quick_view: false,
            panel_count: Default::default(),
            third_override: None,
            term_width: 80,
            term_height: 24,
            perm_records: None,
            mono_epoch: Instant::now(),
            burst: false,
            perm_record_hook: None,
            perm_delete_hook: None,
            theme: theme::builtin("mdir").expect("mdir is built in"),
            mode: Mode::Classic,
            config_dir: None,
            start: Default::default(),
            settings: config::load_settings(None),
            icons_on: false,
            host: None,
            owners: Default::default(),
            // Tests never look at the real terminal: only a forced `nerd` is on.
            icons_resolve: if cfg!(test) {
                |m| m == crate::icons::IconMode::Nerd
            } else {
                crate::nerdfont::system_resolve
            },
            icons_auto: None,
            truecolor: true,
            screen: None,
            editor_vars: (std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok()),
            editor_runner: editor::system_runner(),
            pending_edit: None,
            undone_rename: None,
            undo_older: None,
            waiting_edit: None,
            waiting_run: None,
            waiting_ask: None,
            waiting_instead: None,
            undone_gone: Default::default(),
            uploads: Vec::new(),
            uploader: Arc::new(remote_ops::upload_replace),
            failed_copies: Vec::new(),
            keep_temp: Vec::new(),
            preview: PreviewState::new(),
            preview_runner: Arc::new(preview::preview_path),
            away: Arc::new(crate::cloud::path_not_downloaded),
            preview_debounce: Duration::from_millis(80),
            viewer: None,
            viewer_loader: Arc::new(|p| preview::preview_path_with(p, preview::Limits::VIEWER)),
            viewer_load: None,
            viewer_session: None,
            viewer_readonly: false,
            follow: None,
            du: None,
            monitor: None,
            monitor_tab: monitor_view::Tab::default(),
            tool_sizes: Default::default(),
            tool_lead: None,
            window_jump: None,
            docker: None,
            docker_local: docker_glue::default_local(),
            services: None,
            services_local: services_glue::default_local(),
            packages: None,
            packages_local: packages_glue::default_local(),
            list_readers: Arc::default(),
            reader_stop: toolwin_glue::READER_STOP,
            cron: None,
            cron_form: None,
            cron_orphans: Vec::new(),
            cron_local: cron_glue::default_local(),
            cron_backups: cron_glue::default_backups(),
            git: None,
            git_reader: git_glue::default_reader(),
            git_writer: git_write_glue::default_writer(),
            git_write: git_write_glue::Writing::default(),
            pending_large: None,
            archive_ask_bytes: crate::archive::ASK_BYTES,
            menu: None,
            launcher: launcher::system_launcher(),
            text_probe: Arc::new(probe_text),
            pending_run: None,
            update: None,
            pending_update: None,
            pending_packages: None,
            packages_pasted: None,
            packages_last_key: None,
            keys_seen: 0,
            cmdline: None,
            filter_input: None,
            rename: None,
            cmd_history: History::default(),
            complete: complete_glue::Completion::new(std::env::var_os("PATH")),
            pending_shell: None,
            pending_monitor: None,
            monitor_env: crate::sysmon::Env::system(),
            shell_path: cmdline::default_shell(
                std::env::var_os("SHELL"),
                std::env::var_os("PATH"),
                cfg!(windows),
            ),
            home_dir: dirs::home_dir(),
            system_dirs: crate::permdel::system_folders(),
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
            osc_out: std::collections::VecDeque::new(),
            clip_busy: Arc::new(AtomicBool::new(false)),
            clip_osc_rx,
            clip_osc_tx,
            spawn_tx,
            spawn_rx,
            pack: None,
            perm: None,
            #[cfg(test)]
            finish_by: None,
            perm_reload: [false; 2],
            checksum: None,
            pending_checksum: VecDeque::new(),
            cmd: Arc::new(SystemCmd),
            // the caller gives it (`startup::UserDirs`): a test never makes
            // a folder in the real cache
            control_path: PathBuf::new(),
            ssh_hosts: Vec::new(),
            ssh_config_path: None,
            // the programs fill it at start (see `startup`); tests have none
            drives: Vec::new(),
            places: Default::default(),
            drive_source: crate::drives::Source::none(),
            server_ui: Default::default(),
            drive_slow_after: Duration::from_millis(1500),
            local_cwds: [None, None],
            connecting: [None, None],
            connect_to: Default::default(),
            netcheck: None,
            net: Arc::new(crate::netcheck::SystemNet),
            connect_gen: 0,
            connect_cancel: Default::default(),
            connect_tx,
            connect_rx,
            pending_master: VecDeque::new(),
            batch_login: false,
            base_lang: crate::i18n::Lang::default(),
            favorites: crate::places::Hotlist::default(),
            history: crate::places::History::default(),
            seen: [None, None],
            tree: None,
            search: None,
            search_flags: crate::search::Flags::default(),
            jump: None,
            palette: None,
            palette_recent: Vec::new(),
            palette_settle: PALETTE_SETTLE,
            palette_guard_until: None,
            palette_at: None,
            palette_ran_at: None,
            palette_paste_gap: PALETTE_PASTE_GAP,
            dir_jump: None,
            visits: crate::frecency::Frecency::default(),
            visit_watch: [None, None],
            visit_now: None,
            visit_saver: None,
            visit_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            visit_failed: Arc::new(AtomicBool::new(false)),
            visit_commit: Arc::new(|dir, changes| {
                crate::frecency::commit(dir, changes).map(|_| ())
            }),
            zox_spawn: |job| {
                std::thread::Builder::new()
                    .name("hdir-zoxide".into())
                    .spawn(job)
                    .map(|_| ())
            },
            zoxide: Arc::new(crate::zoxide::Disabled),
            zox_tx,
            zox_rx,
            zox_inflight: false,
            zox_add_tx: None,
            zox_add_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            report_missing: None,
            goto_hidden: [None; 2],
            asked_again: [None; 2],
            compare: None,
            dircmp: None,
            cleanup: None,
            downloads_dir: cleanup_glue::default_downloads(),
            cleanup_folder: None,
            cleanup_delete: None,
            finder: None,
            shell_pane: None,
            shells_behind: Vec::new(),
            shell_start: shell_glue::starter(),
            clip_reader: shell_glue::clip_reader(),
            clip_read: None,
            shells_ending: Vec::new(),
            work_box: None,
            box_left: false,
            cleanup_rescan: false,
            leaving: [None, None],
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
            tree_find_gather: Duration::from_millis(150),
            tree_find_cap: crate::tree::FIND_CAP,
            fav_saver: None,
            fav_reply,
            fav_replies,
            fav_incoming: None,
            fav_seq: 0,
            fav_synced: crate::places::Hotlist::default(),
            fav_moves: Vec::new(),
            fav_pending: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            fav_unsaved: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fav_locked_out: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fav_retried: false,
            fav_stale: None,
            fav_check_wanted: false,
            fav_absent: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            place_tx,
            place_rx,
            place_asked: Vec::new(),
            place_wanted: None,
            pair_tx,
            pair_rx,
            pair_wanted: None,
            pair_seq: 0,
            pair_running: Vec::new(),
            // listable, not just there: a locked folder keeps the panel
            place_check: Arc::new(|dir| {
                crate::platform::without_disk_dialog(|| {
                    std::fs::read_dir(crate::platform::exact(dir)).is_ok()
                })
            }),
            cd_pending: None,
            connect_from: [None, None],
            cd_running: Arc::default(),
            remote_running: Arc::default(),
            waiting_said: None,
            discard_input: if cfg!(test) {
                Arc::new(|| {})
            } else {
                Arc::new(crate::term::discard_typed)
            },
            interrupted: if cfg!(test) {
                || false
            } else {
                crate::term::termination_requested
            },
            cd_spawn: |job| std::thread::Builder::new().spawn(job).map(drop),
            cd_lookup: Arc::new(cmdline::reach),
            // (tests take the answer at once however slow the machine is; one
            // that is about the waiting sets its own)
            cd_wait: if cfg!(test) {
                Duration::from_secs(60)
            } else {
                CD_WAIT
            },
            clock: std::time::SystemTime::now,
            drawn_minute: None,
            splash_wanted: false,
            splash: None,
            watch: crate::watch::WatchState::off(),
            restore: crate::restore::Session::default(),
        }
    }

    /// Ask for the start screen. Whether it is shown is decided by
    /// [`App::configure`], once it has read the `splash` setting and the
    /// warnings; an `App` that never asks (tests) never shows one.
    pub fn want_splash(&mut self) {
        self.splash_wanted = true;
    }

    /// Put the start screen up now, for `timeout` after its first draw.
    pub fn show_splash(&mut self, timeout: Duration) {
        self.splash = Some(crate::splash::State::new(timeout));
    }

    /// Whether the start screen is up.
    pub fn splash_active(&self) -> bool {
        self.splash.is_some()
    }

    /// Use the OS file watcher for `auto_refresh` (the real program; `new`
    /// leaves it off so tests never start one).
    pub fn enable_auto_refresh(&mut self) {
        self.watch = crate::watch::WatchState::real();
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
        if self.settings_unread(crate::i18n::t("다시 읽을 수 없음", "cannot be read again"))
        {
            return;
        }
        let dir = self.config_dir.clone();
        let (resolve_icons, auto) = (self.icons_resolve, self.icons_auto);
        self.task = Some(BgTask::spawn(BgKind::ConfigReload, move || {
            match config::reload_settings(dir.as_deref()) {
                Ok(settings) => {
                    // `auto` reads a file, so it is decided here, off the UI thread
                    let icons_on = resolve_icons_with(resolve_icons, auto, settings.icons);
                    BgResult::Settings(Box::new(settings), icons_on)
                }
                Err(why) => BgResult::SettingsKept(why),
            }
        }));
        self.status = Some(crate::i18n::t("설정 읽는 중…", "Reloading config…").into());
    }

    /// A reload found a config that can not be read or parsed: nothing
    /// changes but the warnings, which say so once.
    fn keep_settings(&mut self, why: config::Unread) {
        let note = match why {
            config::Unread::Io(e) => crate::tr!(
                "config: config.toml 읽기 실패, 지금 설정을 그대로 씀: {e}",
                "config: could not read config.toml, keeping the current settings: {e}"
            ),
            config::Unread::Parse(why) => crate::tr!(
                "config: config.toml 해석 실패, 지금 설정을 그대로 씀: {why}",
                "config: config.toml could not be parsed, keeping the current settings: {why}"
            ),
        };
        let settings = &mut self.settings;
        if let Some(old) = settings.kept_note.replace(note.clone()) {
            settings.warnings.retain(|w| *w != old);
        }
        settings.warnings.insert(0, note);
        self.status = config::warning_summary(&settings.warnings);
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

    /// The help box: a searchable modal over the current screen.
    fn open_help_box(&mut self, kind: Page) {
        let (title, sections) = self.page_tables(kind);
        self.status = None;
        self.invalidate_probe();
        let mut page = TextScreen::table(title, sections, String::new(), true);
        page.page_kind = kind;
        self.screen = Some(page);
    }

    /// The title and tables of a page of kind `kind`, from the settings in
    /// force.
    fn page_tables(&self, kind: Page) -> (&'static str, Vec<help_table::Section>) {
        match kind {
            Page::Text => ("", Vec::new()),
            Page::Help => {
                let mut sections =
                    screen::help_sections_with(&self.settings.keymap, &self.settings.leader);
                self.add_leader_help(&mut sections, Context::Panel);
                sections.extend(crate::leader::help_other_sections(&self.settings.leader));
                (crate::i18n::t("도움말", "Help"), sections)
            }
            Page::ViewerHelp => {
                let mut leader = Vec::new();
                self.add_leader_help(&mut leader, Context::Viewer);
                let sections = screen::viewer_help_sections(&self.settings.keymap, leader);
                (crate::i18n::t("도움말 (뷰어)", "Help (viewer)"), sections)
            }
            Page::KeySettings { file_exists } => {
                let path = self.config_dir.as_deref().map(config::config_file);
                let preset = self.settings.config.keys.preset.as_deref();
                let sections = screen::key_settings_sections(
                    path.as_deref(),
                    file_exists,
                    preset.unwrap_or("mdir"),
                    &self.settings.keymap,
                    &self.settings.leader,
                );
                (crate::i18n::t("키 설정", "Key settings"), sections)
            }
        }
    }

    /// F1: every binding of the current keymap.
    pub fn open_help(&mut self) {
        self.open_help_box(Page::Help);
    }

    /// Config file location plus the current bindings.
    pub fn open_key_settings(&mut self) {
        let path = self.config_dir.as_deref().map(config::config_file);
        // (a folder that does not answer is not asked again on this thread)
        let file_exists =
            !self.config_hangs() && path.as_deref().is_some_and(std::path::Path::is_file);
        let kind = Page::KeySettings { file_exists };
        let (title, sections) = self.page_tables(kind);
        self.status = None;
        self.invalidate_probe();
        let mut page = TextScreen::table(title, sections, self.close_hint(), false);
        page.page_kind = kind;
        self.screen = Some(page);
    }

    /// The keymap changed: what an open window copied from the old one is
    /// made again, without moving the user. (Everything else reads the
    /// settings as it is drawn.)
    fn renew_key_texts(&mut self) {
        if let Some(kind) = self.screen.as_ref().map(|s| s.page_kind) {
            let tables = (kind != Page::Text).then(|| self.page_tables(kind));
            let hint = self.close_hint();
            if let Some(page) = self.screen.as_mut() {
                // (the help box has its own line under it)
                if !page.is_modal() {
                    page.footer = hint;
                }
                if let Some((title, sections)) = tables {
                    page.renew(title, sections);
                }
            }
        }
        if let Some(palette) = self.palette.as_mut() {
            palette.rekey(&self.settings.keymap);
        }
        // an open leader menu: without a leader key or a menu for this screen
        // it is not drawn, so it must not take the next key either
        if let Some((ctx, mut nav)) = self.leader.take()
            && !self.settings.leader.keys.is_empty()
            && let Some(root) = self.leader_group(ctx)
        {
            // (its title names the keys that led into it)
            if root.at(&nav.path).is_none() {
                nav = Default::default();
            }
            self.leader = Some((ctx, nav));
        }
        let [favorites, history] = self.tree_place_keys();
        if let Some(tree) = self.tree.as_mut() {
            tree.set_place_keys(favorites, history);
        }
        let favorites = self.favorites_hint();
        match self
            .menu
            .as_ref()
            .map(|open| (&open.kind, open.menu.cursor))
        {
            // built again as a whole: its lines name keys, in one language
            Some((MenuKind::Main, cursor)) => {
                self.open_main_menu();
                if let Some(open) = self.menu.as_mut() {
                    open.menu.cursor = cursor;
                }
            }
            // changed in place: its cursor and rows stay
            Some((MenuKind::Favorites, _)) => {
                if let Some(open) = self.menu.as_mut() {
                    open.menu.title = favorites_title().to_string();
                    if let Some(add) = open.menu.items.first_mut() {
                        *add = favorites_add_row();
                    }
                    open.menu.hint = favorites;
                }
            }
            // the rules listed stay as they were chosen; its own lines follow
            Some((MenuKind::OpenWith { .. }, _)) => {
                let viewer = self.viewer_choice();
                if let Some(open) = self.menu.as_mut()
                    && let [.., system, last] = open.menu.items.as_mut_slice()
                {
                    *system = system_choice();
                    *last = viewer;
                    open.menu.title = choose_program_title().to_string();
                }
            }
            _ => {}
        }
    }

    /// How a label names the way to `action` (see `Leader::label_for`).
    fn label_for(&self, ctx: Context, action: Action) -> Option<String> {
        self.settings
            .leader
            .label_for(&self.settings.keymap, ctx, action)
    }

    /// The keys the tree's lists of favorites and recent folders name.
    fn tree_place_keys(&self) -> [Option<String>; 2] {
        [Action::Favorites, Action::History].map(|a| self.label_for(Context::Panel, a))
    }

    /// The last line of the program chooser.
    fn viewer_choice(&self) -> String {
        let label = crate::i18n::t("뷰어", "Viewer");
        match self.label_for(Context::Panel, Action::View) {
            // (Korean puts no space before the bracket here)
            Some(key) => format!("{label}{}({key})", crate::i18n::t("", " ")),
            None => label.to_string(),
        }
    }

    /// The leader key named under the favorites.
    fn favorites_hint(&self) -> Option<String> {
        self.leader_hint_key(Context::Favorites)
            .map(|c| crate::tr!("{c} 메뉴", "{c} menu"))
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
        use crate::i18n::t;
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
        items.push(choose_program_title().to_string());
        let of = |action| self.label_for(Context::Panel, action);
        items.extend(
            [
                (t("즐겨찾기", "Favorites"), of(Action::Favorites)),
                (t("최근 경로", "History"), of(Action::History)),
                (t("디렉터리 트리", "Directory tree"), of(Action::Tree)),
                (t("정렬", "Sort"), of(Action::Sort)),
                (t("파일 찾기", "Find files"), of(Action::FindFiles)),
                (t("이름 일괄 변경", "Rename many"), of(Action::MultiRename)),
                (
                    t("파일 내용 비교", "Compare files"),
                    of(Action::CompareFiles),
                ),
                (t("폴더 비교", "Compare folders"), of(Action::CompareDirs)),
                (t("빠른 보기", "Quick view"), of(Action::QuickView)),
                (t("로그 따라가기", "Follow log"), of(Action::FollowLog)),
                (
                    t("열 구성 전환", "Next column set"),
                    of(Action::CycleColumns),
                ),
                (t("파일 점프", "Jump to file"), of(Action::FileJump)),
                (t("폴더 점프", "Jump to folder"), of(Action::DirJump)),
                (t("작업 목록", "Job list"), of(Action::JobList)),
                (t("실패 기록", "Failure log"), of(Action::FailureLog)),
                (t("별칭 관리", "Aliases"), of(Action::Aliases)),
                (
                    t("명령 팔레트", "Command palette"),
                    of(Action::CommandPalette),
                ),
                (
                    t("영구 삭제", "Delete permanently"),
                    of(Action::DeletePermanent),
                ),
                (
                    t("드라이브·서버", "Drives & servers"),
                    of(Action::Locations),
                ),
                (t("셸 열기", "Open a shell here"), of(Action::Subshell)),
            ]
            .map(|(label, keys)| crate::leader::with_keys(label, keys)),
        );
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("메뉴", "Menu"), items, 0),
            kind: MenuKind::Main,
        });
    }

    /// F11: "add the current folder", then the favorites with their
    /// numbers, labels and separators; the cursor on row `cursor`.
    fn open_favorites(&mut self, cursor: usize) {
        self.fav_stale = None;
        let mut items = vec![favorites_add_row()];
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
            menu: Menu::new(favorites_title(), items, cursor)
                .keeping_end_after(2)
                .with_notes(notes)
                .with_rules(rules)
                .with_hint(self.favorites_hint()),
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
                let cwd = p.cwd.clone();
                self.seen[i] = Some(cwd.clone());
                if !self.restored_here(i) {
                    self.history.visit(&crate::platform::shown_path(&cwd));
                }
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
        // saved as people write it: read back, it goes through `exact` again
        let cwd = crate::platform::shown_path(&panel.cwd);
        if panel.cwd.to_str().is_none() {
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
        self.await_pair();
        if self.pair_waits() {
            self.status = Some(place_wait_msg().into());
        } else if self.pair_wanted.is_some() {
            self.status = Some(goto_glue::cd_waiting_note().into());
        }
    }

    /// Whether the latest pair choice is queued: no check started for it.
    fn pair_waits(&self) -> bool {
        self.pair_wanted.as_ref().is_some_and(|w| !w.asked)
    }

    /// Forget a pair still being checked (something else was chosen).
    fn cancel_pair(&mut self) {
        if self.pair_wanted.take().is_some() {
            self.clear_wait_note();
        }
    }

    /// Forget a folder still being checked: something newer was chosen.
    fn cancel_place(&mut self) {
        if self.place_wanted.take().is_some() {
            self.clear_wait_note();
        }
    }

    /// Take down the note of a folder choice that no longer waits.
    fn clear_wait_note(&mut self) {
        if self.status.as_deref() == Some(place_wait_msg()) {
            self.status = None;
        }
        self.clear_cd_note();
    }

    /// The mount `dir` is in, by the mounts as last read (the disk is not
    /// asked). `None` for `/` and when they are not known.
    fn mount_of(&self, dir: &Path) -> Option<&Path> {
        (self.drives.iter().map(|d| d.root.as_path()))
            .filter(|root| *root != Path::new("/") && dir.starts_with(root))
            .max_by_key(|root| root.components().count())
    }

    /// Whether one more check, of `dirs`, may start beside those `alive`
    /// (when each started, and what it checks).
    fn may_check<'a>(
        &self,
        alive: impl Iterator<Item = (Instant, &'a [PathBuf])> + Clone,
        dirs: &[PathBuf],
    ) -> bool {
        let full = |mount: &Path| {
            let held = alive
                .clone()
                .filter(|(_, theirs)| theirs.iter().any(|d| self.mount_of(d) == Some(mount)));
            held.count() >= PLACE_CHECKS_PER_MOUNT
        };
        if dirs.iter().filter_map(|d| self.mount_of(d)).any(full) {
            return false;
        }
        let now = (self.mono)();
        let (mut all, mut young) = (0, 0);
        for (at, _) in alive {
            all += 1;
            young += usize::from(now.saturating_duration_since(at) < self.drive_slow_after);
        }
        young < PLACE_CHECKS && all < PLACE_CHECKS_MAX
    }

    /// Start the pair that waits once the checks ahead of it grew old.
    fn start_queued_pair(&mut self) -> bool {
        if !self.pair_waits() {
            return false;
        }
        self.start_pair_check();
        !self.pair_waits()
    }

    /// Ask about the latest pair on a worker, unless that is already under
    /// way or too many checks are running.
    fn start_pair_check(&mut self) {
        let Some(w) = self.pair_wanted.as_ref().filter(|w| !w.asked) else {
            return;
        };
        let (id, l, r) = (w.id, w.left.clone(), w.right.clone());
        let dirs = [l.clone(), r.clone()];
        let running = self.pair_running.iter().map(|c| (c.1, c.2.as_slice()));
        if !self.may_check(running, &dirs) {
            return;
        }
        let now = (self.mono)();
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
                if let Some(w) = self.pair_wanted.as_mut() {
                    w.asked = true;
                }
                self.pair_running.push((id, now, dirs));
                if self.status.as_deref() == Some(place_wait_msg()) {
                    // it was queued, now it runs
                    self.status = Some(goto_glue::cd_waiting_note().into());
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

    /// Wait [`App::cd_wait`] for the check just started (both sides are one
    /// answer), as `cd` does, so that a key pressed at once neither cancels
    /// the move nor comes before it.
    fn await_pair(&mut self) {
        if self.cd_wait.is_zero() {
            return;
        }
        let until = Instant::now() + self.cd_wait;
        // (a choice still queued waits for checks that may hang)
        while self.pair_wanted.as_ref().is_some_and(|w| w.asked) {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(answer) = self.pair_rx.recv_timeout(left) else {
                break;
            };
            self.apply_pair_answer(answer);
        }
    }

    /// Apply the finished check of the latest pair choice.
    fn tick_pair(&mut self) -> bool {
        let mut changed = false;
        while let Ok(answer) = self.pair_rx.try_recv() {
            changed |= self.apply_pair_answer(answer);
        }
        changed
    }

    fn apply_pair_answer(&mut self, (id, left_ok, right_ok): PairAnswer) -> bool {
        let mut changed = false;
        self.pair_running.retain(|c| c.0 != id);
        if self.pair_wanted.as_ref().is_some_and(|w| self.pair_void(w)) {
            self.cancel_pair();
            changed = true;
        }
        let Some(choice) = self.pair_wanted.take_if(|w| w.id == id) else {
            self.start_pair_check(); // a slot is free for a waiting choice
            return changed; // an older choice: dropped
        };
        changed = true;
        self.clear_wait_note();
        if left_ok && right_ok {
            let both = self
                .other_panel_hidden()
                .then(|| pair_text(&choice.left, &choice.right));
            self.go_local_dir(0, choice.left);
            self.go_local_dir(1, choice.right);
            // one of them changed out of sight
            if let Some(both) = both {
                self.status = Some(both);
            }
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
        // saved as people write it, not as `\\?\` (read back, `exact` restores it)
        let (left, right) = (
            crate::platform::shown_path(&self.panels[0].cwd),
            crate::platform::shown_path(&self.panels[1].cwd),
        );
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

    /// Whether a favorites save is still in flight.
    pub fn favorites_saving(&self) -> bool {
        self.fav_pending.load(Ordering::SeqCst) > 0
    }

    /// Whether the last favorites save that ended had failed.
    pub fn favorites_unsaved(&self) -> bool {
        self.fav_unsaved.load(Ordering::SeqCst)
    }

    /// Wait (at most `max`) for favorites saves still in flight, before
    /// the program ends, and try what failed once more, waiting longer for
    /// another hdir's lock. `false` when that did not finish or failed too.
    pub fn flush_favorites(&mut self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        if !self.wait_for_file(start + max, start_glue::Start::favorites_held) {
            return false;
        }
        loop {
            while self.fav_pending.load(Ordering::SeqCst) > 0 {
                if start.elapsed() >= max {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !self.fav_unsaved.load(Ordering::SeqCst) {
                return true;
            }
            // only a lock that was not had is worth waiting for again: an IO
            // error (a full disk, a read-only folder) has had its tries
            let left = max.saturating_sub(start.elapsed());
            if self.fav_retried
                || !self.fav_locked_out.load(Ordering::SeqCst)
                || left.is_zero()
                || !self.retry_favorites(left)
            {
                return false;
            }
            self.fav_retried = true;
        }
    }

    // ---- HDIR-215: go back to the last place ----

    /// Ask for the last place: which program this is, and whether a folder
    /// was given on the command line. [`App::configure`] decides, once it
    /// has read the `restore` setting. An `App` that never asks (tests)
    /// restores nothing and saves nothing.
    pub fn want_restore(&mut self, program: crate::restore::Program, arg_given: bool) {
        self.restore.run = Some(crate::restore::Run { program, arg_given });
    }

    /// Look for the folders of the `saved` place on workers; the window is up
    /// on the start folder meanwhile.
    fn begin_restore(&mut self, saved: Option<crate::restore::Saved>) {
        let Some(run) = self.restore.run else {
            return;
        };
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        if !self.settings.restore.applies(run.program) {
            return;
        }
        let swept = dir;
        // nobody waits for it; a thread that cannot start leaves the files
        let _ = std::thread::Builder::new()
            .name("hdir-restore-sweep".into())
            .spawn(move || crate::restore::sweep_stale(&swept, std::time::SystemTime::now()));
        let Some(saved) = saved else {
            return;
        };
        // (a window that was made meanwhile is as it is)
        self.restore.window = self.restore.window.or(saved.window);
        let plan = crate::restore::plan(&saved, run.keeps_start());
        if plan.places.iter().all(Option::is_none) {
            return;
        }
        self.active = plan.active;
        self.restore.from = [
            Some(self.panels[0].cwd.clone()),
            Some(self.panels[1].cwd.clone()),
        ];
        self.restore.pending = Some(crate::restore::Pending::start(
            &plan.places,
            Arc::clone(&self.place_check),
            (self.mono)(),
            self.restore.wait,
        ));
    }

    fn tick_restore(&mut self) -> bool {
        // a panel that moved once has made its choice, even if it comes back
        for i in 0..2 {
            let cwd = &self.panels[i].cwd;
            if self.restore.from[i].as_ref().is_some_and(|f| f != cwd) {
                self.restore.from[i] = None;
            }
            if self.restore.held[i].as_ref().is_some_and(|h| h.cwd != *cwd) {
                self.restore.held[i] = None;
            }
        }
        // the folder must not change under a question or a command being
        // typed: the answer is taken when that is closed
        if self.dialog.is_some() || self.cmdline.is_some() || self.filter_input.is_some() {
            return false;
        }
        let Some(pending) = self.restore.pending.as_mut() else {
            return false;
        };
        let outcomes = pending.poll((self.mono)());
        if pending.is_done() {
            self.restore.pending = None;
        }
        let mut changed = false;
        for o in outcomes {
            changed |= self.apply_restore(o);
        }
        changed
    }

    /// One saved place has an answer: go there, unless the user got to the
    /// panel first.
    fn apply_restore(&mut self, o: crate::restore::Outcome) -> bool {
        use crate::restore::{Held, Kind};
        let i = o.panel;
        let p = &self.panels[i];
        let untouched = self.restore.from[i].as_ref() == Some(&p.cwd)
            // reading its own folder again is not a move
            && p.loading
                .as_ref()
                .is_none_or(|r| r.quiet || r.kind == LoadKind::Reload)
            && p.selected.is_empty()
            && matches!(p.location, Location::Local)
            && self.trash_views[i].is_none();
        if !untouched {
            return false;
        }
        let shown = ui::tilde_path(&o.wanted.dir);
        let note = match &o.kind {
            Kind::Exact => None,
            Kind::Parent(_) => Some(crate::tr!(
                "저장된 폴더가 없어 상위 폴더로 감: {shown}",
                "The saved folder is gone, went to the folder above: {shown}"
            )),
            Kind::Missing => Some(crate::tr!(
                "저장된 폴더를 찾을 수 없음: {shown}",
                "Saved folder not found: {shown}"
            )),
            Kind::TimedOut => Some(crate::tr!(
                "저장된 폴더가 응답하지 않아 현재 폴더에 머묾: {shown}",
                "The saved folder did not answer, staying here: {shown}"
            )),
        };
        let (dir, name) = match o.kind {
            Kind::Exact => (o.wanted.dir.clone(), o.wanted.name.clone()),
            // the name belongs to the folder that is gone
            Kind::Parent(ref d) => (d.clone(), None),
            Kind::Missing | Kind::TimedOut => {
                // not forgotten: the file keeps it while the panel stays
                self.restore.held[i] = Some(Held {
                    cwd: self.panels[i].cwd.clone(),
                    place: o.wanted,
                });
                if self.status.is_none() {
                    self.status = note;
                }
                return true;
            }
        };
        // not `go_local_dir`: that clears the status (a config warning)
        let id = self.next_id();
        let req = self.panels[i].begin_change_dir(id, dir, name, LoadKind::Enter);
        self.restore.landed[i] = Some(req.dir.clone());
        self.dispatch(i, req);
        if self.status.is_none() {
            self.status = note;
        }
        true
    }

    /// Whether panel `i`, done loading, shows the folder the program took it
    /// back to: not a visit of the user's. Leaving it once ends that.
    fn restored_here(&mut self, i: usize) -> bool {
        let here = self.restore.landed[i].as_ref() == Some(&self.panels[i].cwd);
        if !here {
            self.restore.landed[i] = None;
        }
        here
    }

    /// The place to save at the end of the run: `None` when this program does
    /// not restore (the `restore` setting), or there is nowhere to save.
    pub fn place_to_save(&self) -> Option<(PathBuf, crate::restore::Saved)> {
        use crate::restore::{Showing, keep_unreached, place_of};
        let run = self.restore.run?;
        if !self.settings.restore.applies(run.program) || self.place_unread() {
            return None;
        }
        let dir = self.config_dir.clone()?;
        let mut panels = [None, None];
        for (i, slot) in panels.iter_mut().enumerate() {
            let p = &self.panels[i];
            let showing = match &p.location {
                Location::Remote(_) => Showing::Remote {
                    last_local: self.local_cwds[i].clone(),
                },
                Location::Archive(a) => Showing::Archive {
                    file: a.path.clone(),
                },
                Location::List(_) => Showing::List,
                _ if self.trash_views[i].is_some() => Showing::Trash,
                _ => Showing::Folder,
            };
            // a folder still being entered is where the user is going
            let (cwd, focus) = match (&showing, &p.loading) {
                (Showing::Folder, Some(req))
                    if !req.quiet && req.kind != LoadKind::Reload && req.location.is_none() =>
                {
                    (req.dir.as_path(), req.focus.as_deref())
                }
                _ => (p.cwd.as_path(), p.current().map(|e| e.os_name.as_os_str())),
            };
            let current = place_of(&showing, cwd, focus);
            *slot = keep_unreached(
                current,
                cwd,
                self.restore
                    .pending
                    .as_ref()
                    .and_then(|x| x.waiting_for(i))
                    .zip(self.restore.from[i].as_deref()),
                self.restore.held[i].as_ref(),
            );
        }
        Some((
            dir,
            crate::restore::Saved {
                active: self.active.min(1),
                panels,
                window: self.restore.window,
            },
        ))
    }

    /// Take the active panel to the local folder `dir`. A missing folder is
    /// reported and the panel stays where it is.
    fn go_to_place(&mut self, dir: PathBuf) {
        self.go_to_place_on(self.active, dir, false);
    }

    /// The top folder of a drive, for panel `idx`. A drive may not answer:
    /// it is checked on a worker first, as `cd` looks its folder up, so that
    /// a dead one never takes the panel's loader.
    fn go_to_drive(&mut self, idx: usize, root: PathBuf) {
        self.go_to_place_on(idx, root, true);
    }

    fn go_to_place_on(&mut self, idx: usize, dir: PathBuf, check: bool) {
        self.cancel_pair();
        self.cancel_place();
        let remote = self.panels[idx].location.is_remote();
        if !remote && !check {
            // a local panel loads it on the loader and keeps its folder on error
            self.go_local_dir(idx, dir);
            return;
        }
        // leaving a server: check the folder first (on a worker: a stat can
        // hang on a dead mount), so a bad choice keeps the remote panel
        self.status = None;
        self.place_wanted = Some(PlaceChoice {
            panel: idx,
            remote,
            generation: self.connect_gen,
            from: (
                self.panels[idx].cwd.clone(),
                self.panels[idx].loading.as_ref().map(|l| l.dir.clone()),
            ),
            dir,
        });
        self.check_place();
        self.await_place();
        if self.place_waits() {
            self.status = Some(place_wait_msg().into());
        } else if self.place_wanted.is_some() {
            self.status = Some(goto_glue::cd_waiting_note().into());
        }
    }

    /// Whether the latest choice still waits for a free check.
    fn place_waits(&self) -> bool {
        (self.place_wanted.as_ref())
            .is_some_and(|w| !self.place_asked.iter().any(|(d, _)| *d == w.dir))
    }

    /// Start the choice that waits once the checks ahead of it grew old.
    fn start_queued_place(&mut self) -> bool {
        if !self.place_waits() {
            return false;
        }
        self.check_place();
        if self.place_waits() {
            return false;
        }
        if self.status.as_deref() == Some(place_wait_msg()) {
            self.status = Some(goto_glue::cd_waiting_note().into());
        }
        true
    }

    /// Ask about the latest choice on a worker, unless that is already under
    /// way or too many are; the answer arrives in `tick_place`.
    fn check_place(&mut self) {
        if !self.place_waits() {
            return;
        }
        let Some(dir) = self.place_wanted.as_ref().map(|w| w.dir.clone()) else {
            return;
        };
        let asked = self.place_asked.iter();
        let asked = asked.map(|(d, at)| (*at, std::slice::from_ref(d)));
        if !self.may_check(asked, std::slice::from_ref(&dir)) {
            return;
        }
        let now = (self.mono)();
        let (tx, check) = (self.place_tx.clone(), Arc::clone(&self.place_check));
        let asked = dir.clone();
        let started = std::thread::Builder::new()
            .name("hdir-place".into())
            .spawn(move || {
                // a check that panics still answers (as a failure)
                let ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(&asked)))
                    .unwrap_or(false);
                let _ = tx.send((asked, ok));
            });
        match started {
            Ok(_) => self.place_asked.push((dir, now)),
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
            .filter(|p| !crate::platform::same_dir(p, &here))
            .take(TREE_RECENT)
            .collect();
        let [favorites, history] = self.tree_place_keys();
        tree.set_place_keys(favorites, history);
        tree.set_places(&self.favorites.places(), &recent);
        let wanted = tree.wanted();
        self.tree = Some(tree);
        self.read_tree(wanted);
        self.check_favorites();
    }

    /// Alt+F7: ask what to find under the active panel's folder.
    fn open_find_files(&mut self) {
        // a remote panel searches on its server (`crate::grep_remote`)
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
        let root = self.active_panel().cwd.clone();
        let text = (!text.is_empty()).then_some(text);
        // a remote panel: the search runs on its server
        let session = self.active_panel().location.session().cloned();
        self.status = None;
        self.spawn_search(root, pattern, text, session);
    }

    /// The results page of a search with the flags in use: here, or on the
    /// server of `session`.
    fn spawn_search(
        &mut self,
        root: PathBuf,
        pattern: String,
        text: Option<String>,
        session: Option<Arc<RemoteSession>>,
    ) {
        let hidden = self.active_panel().show_hidden;
        // the walker slots are the tree walks' too: a search that finds
        // them taken (a worker stuck on a dead mount) waits, and says so
        let slots = crate::search_view::Slots::new(Arc::clone(&self.walkers_live), TREE_WALKERS);
        let mut flags = self.search_flags;
        let regex_error = text
            .as_deref()
            .and_then(|t| crate::search::Needle::compile(t, flags.regex, flags.case).err());
        if regex_error.is_some() {
            // the regex flag kept from an earlier search must not lock the
            // text out: find it as text, and say so (Alt+R turns it back)
            flags.regex = false;
            self.search_flags.regex = false;
        }
        let results_left = self.active == 0;
        let spawned = match session {
            Some(s) => Ok(crate::search_view::SearchView::spawn_remote(
                s, root, pattern, text, hidden, flags,
            )),
            None => crate::search_view::SearchView::spawn_flagged(
                root, pattern, text, hidden, flags, slots,
            ),
        };
        match spawned {
            Ok(mut view) => {
                // the results where the active panel is, the preview beside
                view.results_left = results_left;
                self.search = Some(view);
            }
            // plain text always compiles; kept for safety
            Err(e) => self.status = Some(e),
        }
        if let Some(e) = regex_error {
            let e = crate::search_view::clean(&e.replace('\n', " "));
            self.status = Some(crate::tr!(
                "정규식 오류로 글자 그대로 찾음: {e}",
                "Not a regex (정규식), found as text: {e}"
            ));
        }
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
        if self.active_panel().is_list() {
            self.open_list_rename();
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

    /// [`Self::open_multi_rename`] on a list of found files: they are in many
    /// folders, whose names a worker reads for the preview.
    fn open_list_rename(&mut self) {
        let names = self.selected_or_current();
        if self.refuse_unread(&names) {
            return;
        }
        let wanted: std::collections::HashSet<&OsStr> =
            names.iter().map(OsString::as_os_str).collect();
        let panel = self.active_panel();
        let listing = match panel.all.is_empty() {
            true => &panel.entries,
            false => &panel.all,
        };
        // (in the order of the list: the counter follows it)
        let items: Vec<(PathBuf, bool)> = listing
            .iter()
            .filter(|e| e.kind != EntryKind::Parent && wanted.contains(e.os_name.as_os_str()))
            .map(|e| (PathBuf::from(&e.os_name), e.kind == EntryKind::Dir))
            .collect();
        if items.is_empty() {
            self.status =
                Some(crate::i18n::t("이름을 바꿀 항목이 없음", "Nothing to rename").into());
            return;
        }
        let root = panel.cwd.clone();
        let form = crate::rename_view::RenameForm::for_list(
            self.active,
            root.clone(),
            items,
            |rel| match rel.as_os_str().is_empty() {
                true => root.clone(),
                false => panel.path_of(rel.as_os_str()),
            },
            crate::rename_view::read_names,
        );
        self.status = None;
        self.rename = Some(form);
    }

    fn tick_rename(&mut self) -> bool {
        self.rename.as_mut().is_some_and(|f| f.poll())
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
                self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
                let (panel, dir) = (form.panel, form.dir.clone());
                if let Some(groups) = form.groups() {
                    let (r, g) = (dir.clone(), groups.clone());
                    let kind = BgKind::MultiRenameIn {
                        panel,
                        root: dir,
                        groups,
                    };
                    self.task = Some(BgTask::spawn(kind, move || {
                        let fold = crate::rename::Rules::default().fold_case;
                        let marks = std::cell::RefCell::default();
                        let run = |d: &std::path::Path, p: &[(String, String)]| {
                            crate::rename::apply_marked(d, p, fold, &marks)
                        };
                        let done = crate::rename::apply_groups(&r, &g, &run);
                        BgResult::MultiRename(done.map(|()| marks.into_inner()))
                    }));
                    return;
                }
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
                        let marks = std::cell::RefCell::default();
                        let run = |d: &std::path::Path, p: &[(String, String)]| {
                            crate::rename::apply_marked(d, p, fold, &marks)
                        };
                        let g = [crate::rename::Group { dir: d, pairs: p }];
                        let done = crate::rename::apply_groups(&g[0].dir, &g, &run);
                        BgResult::MultiRename(done.map(|()| marks.into_inner()))
                    },
                ));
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
            Dialog::confirm(crate::i18n::t("계획대로 복사", "Copy as planned"), lines).reflow(),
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
            self.status = Some(self.line_full());
            return;
        }
        let at = |root: &Path, rel: &Path| {
            if rel.as_os_str().is_empty() {
                root.to_path_buf()
            } else {
                crate::platform::exact(&root.join(rel))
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
                        dst: dst.as_ref().map_or_else(
                            || crate::platform::join_exact(&dest_dir, name),
                            |d| crate::platform::exact(&to.join(&d.rel)),
                        ),
                        dst_seen: dst.as_ref().map(crate::job::Seen::of),
                        landing: crate::platform::join_exact(&dest_dir, name),
                    })
                    .collect();
                crate::job::CopyBatch {
                    sources: b
                        .names
                        .iter()
                        .map(|n| crate::platform::join_exact(&src_dir, n))
                        .collect(),
                    dest_dir,
                    checks,
                }
            })
            .collect();
        self.dircmp = None;
        self.status = None;
        let (from, to) = (
            crate::platform::shown(&left),
            crate::platform::shown(&right),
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
            return Ok((active.entry_path(picked[0]), active.entry_path(picked[1])));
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
        let (a, b) = (active.entry_path(mine), other.entry_path(theirs));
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

    /// Ctrl+P: the jump popup on the active panel's folder.
    fn open_file_jump(&mut self) {
        if self.active_panel().location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 파일 점프를 아직 지원하지 않음",
                    "Jumping to a file is not available on remote panels yet",
                )
                .into(),
            );
            return;
        }
        let (root, hidden) = (
            self.active_panel().cwd.clone(),
            self.active_panel().show_hidden,
        );
        self.status = None;
        // the walker slots are shared with the searches and the tree's walks
        let slots = crate::search_view::Slots::new(Arc::clone(&self.walkers_live), TREE_WALKERS);
        self.jump = Some(crate::jump_view::JumpView::open(
            root,
            hidden,
            true,
            slots,
            crate::jump::Config::system(),
        ));
    }

    /// Ctrl+E: the command palette over the panels.
    fn open_command_palette(&mut self) {
        self.status = None;
        self.palette_at = Some(self.panels_at());
        self.palette = Some(crate::palette::Palette::open_for(
            &self.settings.keymap,
            self.job.is_some(),
            crate::perms::panel_caps(&self.active_panel().location).chmod,
            &self.palette_recent,
        ));
    }

    fn handle_palette_key(&mut self, key: KeyEvent) {
        use crate::palette::Event as E;
        let Some(palette) = self.palette.as_mut() else {
            return;
        };
        match palette.key(key) {
            E::None => {}
            E::Close => self.palette = None,
            E::Run(action) => self.run_from_palette(action),
        }
    }

    /// Close the palette, then do what the action's own key does (the same
    /// `panel_action`, so the same guards). The key that chose it is spent:
    /// when the action leaves a window that takes keys (a question, a menu),
    /// an Enter within [`App::palette_settle`] is dropped, so a held Enter
    /// cannot answer it.
    fn run_from_palette(&mut self, action: Action) {
        self.palette = None;
        // a window that came up under the palette (a finished load) could
        // not have been reached by the action's own key either
        if self.takes_keys() {
            self.status = Some(
                crate::i18n::t(
                    "다른 창이 열려 있어 명령을 실행하지 않음",
                    "Another window is open: the command was not run",
                )
                .into(),
            );
            return;
        }
        // it runs where it was opened, not on panels that moved meanwhile
        if self
            .palette_at
            .take()
            .is_some_and(|at| at != self.panels_at())
        {
            self.status = Some(panels_changed_msg().into());
            return;
        }
        crate::palette::remember(&mut self.palette_recent, action);
        self.panel_action(action);
        let now = Instant::now();
        self.palette_guard_until = Some(now + self.palette_settle);
        self.palette_ran_at = Some(now);
    }

    /// Whether a window other than the panels is on the screen and would
    /// act on keys.
    fn takes_keys(&self) -> bool {
        self.dialog.is_some()
            || self.cmdline.is_some()
            || self.filter_input.is_some()
            || self.screen.is_some()
            || self.viewer.is_some()
            || self.follow_takes_keys()
            || self.tool_window().is_some()
            || self.cron_form.is_some()
            || self.git_write.form.is_some()
            || self.menu.is_some()
            || self.tree.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.job_list.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.props.open.is_some()
            || self.compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
            || self.trash_views[self.active].is_some()
    }

    /// Drop an Enter that comes too soon after the palette ran a command
    /// (Enter ran it; a held Enter repeats, a quick second one is a slip),
    /// whatever has opened by then or opens later. Each dropped Enter pushes
    /// the end out, so a held one stays dropped. Any other key is delivered
    /// and ends the window: Enter was let go.
    fn palette_guard_drops(&mut self, key: &KeyEvent) -> bool {
        // "delete⏎y" pasted: no key within a few ms of the Enter that ran the
        // command was typed by a person, so none answers its confirmation
        if key.code != KeyCode::Esc
            && matches!(self.dialog, Some((Dialog::Confirm { .. }, _)))
            && self.palette_ran_at.is_some_and(|at| {
                let since = at.elapsed();
                // Events carry no time, so keys read together with others
                // (`burst`: a paste, or keys that queued up behind a slow
                // draw) cannot be told apart from typing by the clock. They
                // count as pasted for the settle time: the safe side, the
                // person presses the key again.
                since < self.palette_paste_gap || (self.burst && since < self.palette_settle)
            })
        {
            return true;
        }
        let Some(until) = self.palette_guard_until else {
            return false;
        };
        let now = Instant::now();
        if now >= until {
            self.palette_guard_until = None;
            return false;
        }
        if key.code == KeyCode::Enter {
            self.palette_guard_until = Some(now + self.palette_settle);
            return true;
        }
        self.palette_guard_until = None;
        false
    }

    fn tick_jump(&mut self) -> bool {
        self.jump.as_mut().is_some_and(|j| j.poll())
    }

    fn handle_jump_key(&mut self, key: KeyEvent) {
        use crate::jump_view::Event;
        let page = self.page_height;
        let Some(view) = self.jump.as_mut() else {
            return;
        };
        match view.key(key, page) {
            Event::None => {}
            Event::Close => self.jump = None,
            Event::View(path) => self.view_path(path),
            Event::Go(path) => {
                self.jump = None;
                self.go_to_found(&path);
            }
        }
    }

    /// Alt+Z: the folder jump. It opens at once with favorites and hdir's own
    /// record; zoxide's answer (a worker, time limited) is merged in when it
    /// comes.
    fn open_dir_jump(&mut self) {
        use crate::dirjump_view::Zox;
        self.status = None;
        let now = self.now_secs();
        let mut pool = crate::dirjump::Pool::new(crate::frecency::Rules::host());
        pool.add_favorites(&self.favorites.places());
        if self.settings.dir_jump.history {
            pool.add_own(&self.visits, now);
        }
        let ask = self.settings.dir_jump.zoxide;
        let mut view =
            crate::dirjump_view::DirJumpView::open(pool, if ask { Zox::Loading } else { Zox::Off });
        // Enter on the first row should go somewhere: not where the panel is
        // (a found-files list is not its folder: going there leaves the list)
        if !self.active_panel().location.is_remote() && !self.active_panel().is_list() {
            view.hide_when_blank(crate::platform::shown_path(&self.active_panel().cwd));
        }
        self.dir_jump = Some(view);
        if ask {
            self.start_zoxide_query();
        }
    }

    /// Ask zoxide for its list on a worker, unless one is already asked.
    fn start_zoxide_query(&mut self) {
        if self.zox_inflight {
            return;
        }
        let (runner, tx) = (Arc::clone(&self.zoxide), self.zox_tx.clone());
        let started = (self.zox_spawn)(Box::new(move || {
            let _ = tx.send(runner.list());
        }));
        self.zox_inflight = started.is_ok();
        if let Err(e) = started {
            let why = e.to_string();
            if let Some(v) = self.dir_jump.as_mut() {
                v.merge_zoxide(Err(crate::zoxide::Failure::Failed(why)));
            }
        }
    }

    fn tick_dir_jump(&mut self) -> bool {
        let mut changed = false;
        while let Ok(answer) = self.zox_rx.try_recv() {
            self.zox_inflight = false;
            if let Some(v) = self.dir_jump.as_mut() {
                v.merge_zoxide(answer);
                changed = true;
            }
        }
        changed
    }

    fn handle_dir_jump_key(&mut self, key: KeyEvent) {
        use crate::dirjump_view::Event;
        let page = self.page_height;
        let Some(view) = self.dir_jump.as_mut() else {
            return;
        };
        match view.key(key, page) {
            Event::None => {}
            Event::Close => self.dir_jump = None,
            Event::Forget(path) if !self.settings.dir_jump.history => {
                let _ = path;
            }
            Event::Forget(path) => {
                self.visits.forget(&path);
                self.send_visit_changes(vec![crate::frecency::Change::Forget(path)]);
            }
            Event::Go(path) => {
                self.dir_jump = None;
                // the user chose it: counted as soon as the panel is there
                self.visit_now = Some((self.active, path.clone()));
                self.go_to_place(path);
            }
        }
    }

    fn now_secs(&self) -> u64 {
        crate::clock::unix_secs((self.clock)()).max(0) as u64
    }

    /// Count a folder as visited when the user stayed in it: the same folder
    /// shown [`VISIT_DWELL_SECS`] seconds (checked on each tick), or one
    /// picked in the folder jump once it is shown (the folder hdir is left in
    /// counts too, however short the stay: [`finish_visits`](Self::finish_visits)).
    /// A folder only passed
    /// through (Enter, Backspace, a fast walk up a tree) is not counted, a
    /// reload of the same folder is not a new visit, and a folder counts once
    /// per stay. A folder the program went back to at start (`restore`) is not
    /// counted until the user comes to it again. Only local folders are counted (not a remote, archive or
    /// trash panel, nor a path that is not UTF-8).
    fn track_visits(&mut self) {
        if !self.settings.dir_jump.history {
            return;
        }
        let now = self.now_secs();
        // both panels in one folder are one visit
        let mut counted: Option<PathBuf> = None;
        for i in 0..2 {
            let p = &self.panels[i];
            if p.location.is_remote()
                || p.location.is_archive()
                || p.loading.is_some()
                || self.trash_views[i].is_some()
            {
                continue;
            }
            let cwd = p.cwd.clone();
            let wanted = self
                .visit_now
                .as_ref()
                .is_some_and(|(idx, path)| *idx == i && crate::platform::same_dir(path, &cwd));
            let stays = self.visit_watch[i].as_ref().is_some_and(|w| w.path == cwd);
            if !stays {
                let counted = self.restored_here(i);
                self.visit_watch[i] = Some(VisitWatch {
                    path: cwd.clone(),
                    since: now,
                    counted,
                });
            }
            let due = self.visit_watch[i].as_ref().is_some_and(|w| {
                !w.counted && (wanted || now.saturating_sub(w.since) >= VISIT_DWELL_SECS)
            });
            if due {
                if let Some(w) = self.visit_watch[i].as_mut() {
                    w.counted = true;
                }
                if counted.as_ref() != Some(&cwd) {
                    self.count_visit(&cwd, now);
                    counted = Some(cwd);
                }
            }
        }
        // a chosen folder that did not come (missing): forget the choice. A
        // remote panel's choice is checked first, on a worker.
        if let Some((idx, path)) = &self.visit_now
            && self.panels[*idx].loading.is_none()
            && self.place_wanted.is_none()
            && !crate::platform::same_dir(&self.panels[*idx].cwd, path)
        {
            self.visit_now = None;
        }
    }

    /// Count the folder the active panel is in now (when hdir is leaving: a
    /// stay shorter than the dwell time would not be counted otherwise, and
    /// `--cwd-file` leaves the shell there).
    pub fn finish_visits(&mut self) {
        if !self.settings.dir_jump.history {
            return;
        }
        let i = self.active;
        let p = &self.panels[i];
        if p.location.is_remote()
            || p.location.is_archive()
            || p.loading.is_some()
            || self.trash_views[i].is_some()
        {
            return;
        }
        let cwd = p.cwd.clone();
        let now = self.now_secs();
        if self.visit_watch[i]
            .as_ref()
            .is_some_and(|w| w.path == cwd && !w.counted)
        {
            if let Some(w) = self.visit_watch[i].as_mut() {
                w.counted = true;
            }
            self.count_visit(&cwd, now);
        }
    }

    fn count_visit(&mut self, path: &Path, now: u64) {
        // TOML (and zoxide's list) cannot hold what is not UTF-8
        if path.to_str().is_none() || !self.settings.dir_jump.history {
            return;
        }
        // kept without `\\?\`, like the history and the favorites
        let path = &crate::platform::shown_path(path);
        self.visits.visit(path, now);
        self.send_visit_changes(vec![crate::frecency::Change::Visit {
            path: path.to_path_buf(),
            at: now,
        }]);
        let cfg = self.settings.dir_jump;
        // zoxide (and the shell after it) reads plain paths: a part ending in
        // a dot or space would be stored as another folder on Windows
        if cfg.zoxide && cfg.update_zoxide && crate::platform::plain_only(path).is_ok() {
            self.zoxide_add(path);
        }
    }

    /// Tell zoxide about `path` on a worker; not waited for while running (the
    /// end gives it a moment, [`flush_zoxide`](Self::flush_zoxide)), and a full
    /// line drops the folder (it is only a hint for another program's database).
    fn zoxide_add(&mut self, path: &Path) {
        if self.zox_add_tx.is_none() {
            let (tx, rx) = mpsc::sync_channel::<PathBuf>(ZOXIDE_ADD_QUEUE);
            let runner = Arc::clone(&self.zoxide);
            let pending = Arc::clone(&self.zox_add_pending);
            let started = std::thread::Builder::new()
                .name("hdir-zoxide-add".into())
                .spawn(move || {
                    while let Ok(p) = rx.recv() {
                        let _ = runner.add(&p);
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            if started.is_err() {
                return;
            }
            self.zox_add_tx = Some(tx);
        }
        if let Some(tx) = &self.zox_add_tx {
            // counted first: the worker may be done before `try_send` returns
            self.zox_add_pending.fetch_add(1, Ordering::SeqCst);
            if tx.try_send(path.to_path_buf()).is_err() {
                self.zox_add_pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Wait (at most `max`) until zoxide has been told of the folders sent;
    /// false if not. The worker is never joined: `add` may take far longer.
    pub fn flush_zoxide(&self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        while self.zox_add_pending.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    /// Write visits off the UI thread (one worker, in order, changes sent
    /// meanwhile saved together); only a failure is reported.
    fn send_visit_changes(&mut self, changes: Vec<crate::frecency::Change>) {
        if self.visits_wait(&changes) {
            return;
        }
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        if self.visit_saver.is_none() {
            let (tx, rx) = mpsc::channel::<Vec<crate::frecency::Change>>();
            let report = self.spawn_tx.clone();
            let pending = Arc::clone(&self.visit_pending);
            let failed = Arc::clone(&self.visit_failed);
            let commit = Arc::clone(&self.visit_commit);
            let started = std::thread::Builder::new()
                .name("hdir-visits".into())
                .spawn(move || {
                    // changes that could not be written wait for the next try
                    let mut carry: Vec<crate::frecency::Change> = Vec::new();
                    let mut said = false;
                    while let Ok(first) = rx.recv() {
                        let mut taken = 1;
                        let mut batch = std::mem::take(&mut carry);
                        batch.extend(first);
                        while let Ok(more) = rx.try_recv() {
                            batch.extend(more);
                            taken += 1;
                        }
                        match commit(&dir, &batch) {
                            Ok(()) => {
                                failed.store(false, Ordering::SeqCst);
                                said = false;
                            }
                            Err(e) => {
                                failed.store(true, Ordering::SeqCst);
                                // the first failure only: not at every try
                                if !said {
                                    said = true;
                                    let _ = report.send(crate::tr!(
                                        "폴더 기록 저장 실패: {e}",
                                        "Folder history not saved: {e}"
                                    ));
                                }
                                let keep = batch.len().saturating_sub(VISIT_CARRY_MAX);
                                carry = batch.split_off(keep);
                            }
                        }
                        pending.fetch_sub(taken, Ordering::SeqCst);
                    }
                });
            if started.is_err() {
                return;
            }
            self.visit_saver = Some(tx);
        }
        if let Some(tx) = &self.visit_saver {
            self.visit_pending.fetch_add(1, Ordering::SeqCst);
            if tx.send(changes).is_err() {
                self.visit_pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Wait (at most `max`) until the visits sent are written; false if not,
    /// or when the last write failed.
    pub fn flush_visits(&mut self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        if !self.wait_for_file(start + max, start_glue::Start::visits_held) {
            return false;
        }
        while self.visit_pending.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        !self.visit_failed.load(Ordering::SeqCst)
    }

    fn tick_search(&mut self) -> bool {
        self.search.as_mut().is_some_and(|s| s.poll())
    }

    fn handle_search_key(&mut self, key: KeyEvent) {
        match self.settings.keymap.lookup(Context::Search, &key) {
            Some(action) => self.search_action(action),
            None => {
                self.open_leader(&key, Context::Search);
            }
        }
    }

    /// What a key or a leader menu entry does on the search results.
    fn search_action(&mut self, action: Action) {
        if action == Action::FeedPanel {
            self.feed_panel();
            return;
        }
        if matches!(action, Action::SearchRegex | Action::SearchCase) {
            self.toggle_search_flag(action);
            return;
        }
        if self.remote_search_key(action) {
            return;
        }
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
            Action::QuickView if view.preview_on => view.preview_full = !view.preview_full,
            // Enter on a line found: see it (as F3); on a name: go there
            Action::Enter | Action::ShowFolder
                if action == Action::ShowFolder
                    || view.current().is_none_or(|h| h.is_dir || h.line.is_none()) =>
            {
                let Some(hit) = view.current() else {
                    return;
                };
                let path = view.path_of(hit);
                self.search = None;
                self.go_to_found(&path);
            }
            Action::Enter | Action::View | Action::Edit => {
                let Some(hit) = view.current().filter(|h| !h.is_dir) else {
                    return;
                };
                let path = view.path_of(hit);
                let line = hit.line.as_ref().map(|l| l.0);
                let expect = hit.line.as_ref().map(|l| l.1.clone());
                // `n` in the viewer finds the text again (plain text only:
                // the viewer does not read a regex)
                let query = view.text.clone().filter(|_| !view.flags.regex);
                if action == Action::Edit {
                    self.edit_or_sudoedit_at(path, line);
                } else {
                    match line {
                        Some(n) => self.view_path_at(path, n, query, expect),
                        None => self.view_path(path),
                    }
                }
            }
            _ => {}
        }
    }

    /// Enter, F3, F4 and Alt+O on the results of a search on a server: the
    /// viewer reads the file over the session, the folder is the panel's on
    /// that server; the editor cannot open a server's file from here.
    /// Whether the key was taken.
    fn remote_search_key(&mut self, action: Action) -> bool {
        let Some(view) = self.search.as_ref() else {
            return false;
        };
        let Some(session) = view.session.clone() else {
            return false;
        };
        let Some(hit) = view.current() else {
            return matches!(
                action,
                Action::Enter | Action::View | Action::Edit | Action::ShowFolder
            );
        };
        let path = view.path_of(hit);
        let line = hit.line.as_ref().map(|l| l.0);
        let to_folder = action == Action::ShowFolder || (action == Action::Enter && line.is_none());
        match action {
            _ if to_folder => {
                self.search = None;
                self.go_remote_found(&session, &path);
            }
            Action::Enter | Action::View if !hit.is_dir => {
                let expect = hit.line.as_ref().map(|l| l.1.clone());
                let query = view.text.clone().filter(|_| !view.flags.regex);
                match line {
                    Some(n) => self.view_remote_at(session, path, n, query, expect),
                    None => self.view_remote(session, path),
                }
            }
            Action::Edit => {
                self.status = Some(
                    crate::i18n::t(
                        "서버의 파일: Alt+O로 그 폴더에 가서 F4",
                        "A file on the server: Alt+O to its folder, then F4",
                    )
                    .into(),
                );
            }
            Action::Enter | Action::View => {}
            _ => return false,
        }
        true
    }

    /// Alt+R / Alt+C on the results: the same search again with the text
    /// read as a regular expression (or not), or with case mattering (or
    /// not). The choice holds for the next searches too. A text that is no
    /// regular expression keeps the results and says why.
    fn toggle_search_flag(&mut self, action: Action) {
        let Some(view) = self.search.as_ref() else {
            return;
        };
        let Some(text) = view.text.clone() else {
            self.status = Some(
                crate::i18n::t(
                    "이름만 찾은 결과: 정규식·대소문자는 글자 찾기에만 씀",
                    "A name search: regex and case are for finding text",
                )
                .into(),
            );
            return;
        };
        let mut flags = view.flags;
        if action == Action::SearchRegex {
            flags.regex = !flags.regex;
        } else {
            flags.case = !flags.case;
        }
        if let Err(e) = crate::search::Needle::compile(&text, flags.regex, flags.case) {
            let e = crate::search_view::clean(&e.replace('\n', " "));
            self.status = Some(crate::tr!("정규식 오류: {e}", "Not a regex (정규식): {e}"));
            return;
        }
        let (root, pattern) = (view.root.clone(), view.pattern.clone());
        let session = view.session.clone();
        self.search_flags = flags;
        // dropping the old page stops its walk
        self.search = None;
        self.spawn_search(root, pattern, Some(text), session);
    }

    /// Tab on the search results: show them in the active panel as a list
    /// of files from many folders, and close the page. The files are looked
    /// at again on a worker (sizes, times); nothing is searched again.
    fn feed_panel(&mut self) {
        use crate::search_view::State;
        let say = |app: &mut App, ko: &'static str, en: &'static str| {
            app.status = Some(crate::i18n::t(ko, en).into());
        };
        let Some(view) = self.search.as_ref() else {
            return;
        };
        if view.session.is_some() {
            say(
                self,
                "서버에서 찾은 결과는 패널 목록으로 보낼 수 없음",
                "Results found on a server cannot go to a panel list",
            );
            return;
        }
        if matches!(view.state, State::Waiting | State::Running) {
            say(
                self,
                "검색이 끝난 뒤에 보낼 수 있음 (Esc로 멈춤)",
                "Wait for the search to end (Esc stops it) before sending",
            );
            return;
        }
        if view.hits.is_empty() {
            say(self, "보낼 결과가 없음", "No results to send");
            return;
        }
        let idx = self.active;
        let panel = &self.panels[idx];
        // only the folder that was searched: a panel that has moved on, a
        // server or an archive would show paths that are not its own
        let here = matches!(panel.location, Location::Local | Location::List(_))
            && panel.cwd == view.root
            && self.trash_views[idx].is_none();
        if !here {
            say(
                self,
                "패널이 검색한 폴더에 있지 않아 보낼 수 없음",
                "The panel is not in the folder that was searched",
            );
            return;
        }
        let back_focus = match &panel.location {
            // a list fed from a list goes back to the same folder place
            Location::List(old) => old.back_focus.clone(),
            _ => panel.current().map(|e| e.os_name.clone()),
        };
        let query = match &view.text {
            Some(t) => format!("{} \"{t}\"", view.pattern),
            None => view.pattern.clone(),
        };
        let capped = !matches!(view.state, State::Done(s) if !s.capped);
        let session = Arc::new(crate::feed::ListSession::new(
            view.root.clone(),
            query,
            capped,
            back_focus,
        ));
        let entries = crate::feed::entries_from_hits(&view.hits);
        self.search = None;
        self.invalidate_probe();
        self.status = None;
        self.panels[idx].feed_list(session, entries);
        self.reload_panel(idx, None);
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
        let wanted = self
            .tree
            .as_ref()
            .is_some_and(|t| t.search_scope() == crate::tree::Scope::All && t.search_effective());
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
        let now = (self.clock)();
        let (gather, cap) = (self.tree_find_gather, self.tree_find_cap);
        let (Some(f), Some(tree)) = (self.tree_find.as_mut(), self.tree.as_mut()) else {
            return changed;
        };
        if f.done {
            return changed;
        }
        // what a tick takes is merged and sorted once, not batch by batch
        let mut scored: Vec<(u32, PathBuf)> = Vec::new();
        for _ in 0..TREE_FIND_BATCHES {
            match f.rx.try_recv() {
                Ok((generation, id, _)) if generation != f.generation || id != f.id => {}
                Ok((_, _, FindMsg::Batch(b))) => {
                    if b.scores.is_empty() {
                        tree.search_found_push(b.hits);
                    } else {
                        scored.extend(b.scores.into_iter().zip(b.hits));
                        f.first_hit.get_or_insert(now);
                    }
                    changed = true;
                }
                Ok((_, _, FindMsg::Done(sum))) => {
                    f.done = true;
                    f.capped = sum.capped;
                    f.scanned = sum.scanned;
                    f.errors = sum.errors;
                    f.matched = sum.found;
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
        if !scored.is_empty() {
            tree.search_found_push_capped(scored, cap);
        }
        // the cursor lands on the best so far once the gathering is over
        // (a clock set back counts as over)
        if let Some(first) = f.first_hit
            && !tree.search_landed()
            && (f.done || now >= first + gather || now < first)
        {
            tree.search_fuzzy_land();
            changed = true;
        }
        if !f.done {
            // the totals the walkers keep: no message per step
            let seen = (
                f.counts.scanned.load(Ordering::Relaxed),
                f.counts.errors.load(Ordering::Relaxed),
                f.counts.matched.load(Ordering::Relaxed),
            );
            if seen != (f.scanned, f.errors, f.matched) {
                (f.scanned, f.errors, f.matched) = seen;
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
        if !tree.search_effective() {
            return true;
        }
        let fuzzy = tree
            .search_fuzzy_query()
            .map(|query| crate::tree::FuzzySpec {
                query,
                root: tree.root.clone(),
                gather: crate::tree::GATHER_PERIOD,
            });
        let folded = tree.search_folded().map(str::to_string).unwrap_or_default();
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
                    away: crate::cloud::entry_rule(crate::cloud::here()),
                    threads: crate::pwalk::MAX_THREADS,
                    counts: env_counts,
                };
                let sender = tx.clone();
                let fsender = tx.clone();
                let send: Arc<dyn Fn(crate::tree::FindBatch) -> bool + Send + Sync> =
                    Arc::new(move |batch| {
                        sender.send((generation, id, FindMsg::Batch(batch))).is_ok()
                    });
                let sum = match fuzzy {
                    Some(spec) => {
                        // never blocks: a full queue gives the batch back
                        let send: crate::tree::FuzzySend = Arc::new(move |batch| {
                            use std::sync::mpsc::TrySendError;
                            match fsender.try_send((generation, id, FindMsg::Batch(batch))) {
                                Ok(()) => crate::tree::Delivery::Sent,
                                Err(TrySendError::Full((_, _, FindMsg::Batch(b)))) => {
                                    crate::tree::Delivery::Full(b)
                                }
                                Err(TrySendError::Full(_)) => crate::tree::Delivery::Sent,
                                Err(TrySendError::Disconnected(_)) => crate::tree::Delivery::Closed,
                            }
                        });
                        crate::tree::find_fuzzy(&env, &spec, send)
                    }
                    None => crate::tree::find(&env, send),
                };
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
            first_hit: None,
            scanned: 0,
            errors: 0,
            matched: 0,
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
        // the page keys of the tree page through the matches; a key that is
        // text, moves the caret, deletes, or is Ctrl+G does that
        let chord = key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::CONTROL);
        let free = match key.code {
            KeyCode::Char('g' | 'G') if key.modifiers.contains(KeyModifiers::CONTROL) => false,
            KeyCode::Char(_) => chord,
            KeyCode::PageUp | KeyCode::PageDown | KeyCode::Insert | KeyCode::F(_) => true,
            _ => false,
        };
        let pages = match self.settings.keymap.lookup(Context::Tree, &key) {
            Some(Action::PageUp) if free => -1,
            Some(Action::PageDown) if free => 1,
            _ => 0,
        };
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
                    && tree.search_effective()
                    && tree.search_status().1 == 0
                    && (self.find_due.is_some()
                        || self.tree_find.as_ref().is_some_and(|f| !f.done));
                if waiting {
                    start_now = self.find_due.is_some();
                } else {
                    // still gathering: the best hit so far is where it stays
                    tree.search_fuzzy_land();
                    tree.search_accept();
                    self.stop_find();
                }
            }
            // Home and End move the caret of the query: not the list's
            _ if pages != 0 => tree.search_page(pages),
            // Ctrl+G: fuzzy matching on or off (fixed, like Tab; a key the
            // user gave the tree's close action keeps that job, above)
            KeyCode::Char('g' | 'G')
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                tree.search_toggle_fuzzy();
                again = true;
            }
            KeyCode::Up => tree.search_step(-1),
            KeyCode::Down => tree.search_step(1),
            KeyCode::Tab => {
                tree.search_toggle_scope();
                again = true;
            }
            // the plain way to Ctrl+G
            KeyCode::BackTab => {
                tree.search_toggle_fuzzy();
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
            Action::Parent => tree.go_parent(),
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
    /// [`App::await_pair`] for the folder just chosen on a server panel.
    fn await_place(&mut self) {
        if self.cd_wait.is_zero() {
            return;
        }
        let until = Instant::now() + self.cd_wait;
        while self.place_wanted.is_some() && !self.place_waits() {
            let left = until.saturating_duration_since(Instant::now());
            let Ok(answer) = self.place_rx.recv_timeout(left) else {
                break;
            };
            self.apply_place_answer(answer);
        }
    }

    fn tick_place(&mut self) -> bool {
        let mut changed = false;
        while let Ok(answer) = self.place_rx.try_recv() {
            changed |= self.apply_place_answer(answer);
        }
        changed
    }

    fn apply_place_answer(&mut self, (dir, ok): (PathBuf, bool)) -> bool {
        let mut changed = false;
        self.place_asked.retain(|(d, _)| *d != dir);
        // a reconnect, a switch or another folder meanwhile: drop it
        let void = |w: &PlaceChoice| {
            let p = &self.panels[w.panel];
            let moved = p.cwd != w.from.0 && w.from.1.as_ref() != Some(&p.cwd);
            // chosen later than this one, and still being read
            let newer = (p.loading.as_ref())
                .is_some_and(|l| l.dir != p.cwd && w.from.1.as_ref() != Some(&l.dir));
            w.generation != self.connect_gen || p.location.is_remote() != w.remote || moved || newer
        };
        if self.place_wanted.as_ref().is_some_and(void) {
            self.place_wanted = None;
            self.clear_cd_note();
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
            return changed;
        };
        changed = true;
        self.clear_cd_note();
        if ok {
            self.go_local_dir(choice.panel, dir);
        } else {
            let shown = ui::tilde_path(&dir);
            self.status = Some(crate::tr!(
                "폴더를 열 수 없음: {shown}",
                "Cannot open the folder: {shown}"
            ));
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
        if self.settings_unread(crate::i18n::t(
            "테마를 이번에만 쓰고 저장하지 않음",
            "the theme is for this run, not saved",
        )) {
            return;
        }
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
        if self.server_actions_left(&key) {
            return;
        }
        if self.server_list_key(&key) || self.location_menu_typed(&key) {
            return;
        }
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
        match self.settings.keymap.lookup(Context::Menu, &key) {
            Some(action) => self.menu_action(action),
            None if in_favorites => {
                self.open_leader(&key, Context::Favorites);
            }
            None => {}
        }
    }

    /// A menu-context action on the open menu (also from the favorites'
    /// leader menu).
    fn menu_action(&mut self, action: Action) {
        let in_favorites = matches!(
            self.menu.as_ref().map(|m| &m.kind),
            Some(MenuKind::Favorites)
        );
        if in_favorites {
            let row = self.menu.as_ref().map_or(0, |m| m.menu.cursor);
            if self.favorites_menu_action(action, row) {
                return;
            }
        }
        let Some(open) = self.menu.as_mut() else {
            return;
        };
        let before = open.menu.cursor;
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
                            self.sort_by(key);
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => {}
                }
                return;
            }
            MenuKind::CopyPath(choices) => {
                let choices = choices.clone();
                match event {
                    MenuEvent::Chosen(i) => {
                        self.menu = None;
                        if let Some(&(format, sep)) = choices.get(i) {
                            self.copy_paths_as(format, sep);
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
            MenuKind::ServerActions { .. } => {
                self.server_actions_event(event);
                return;
            }
            MenuKind::Location { panel, rows, .. } => {
                use crate::locations::Row;
                let panel = *panel;
                match event {
                    MenuEvent::Chosen(i) => {
                        let row = rows.get(i).cloned();
                        self.menu = None;
                        match row {
                            Some(Row::Local) => self.switch_local(panel),
                            Some(Row::Drive(d)) => self.go_to_drive(panel, d.root),
                            Some(Row::Host { server, .. } | Row::Server { server, .. }) => {
                                self.connect_server(panel, server, None)
                            }
                            Some(Row::Rule) | None => {}
                        }
                    }
                    MenuEvent::Cancelled => self.menu = None,
                    _ => self.step_over_rule(before),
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
                    MENU_FOLLOW => self.panel_action(Action::FollowLog),
                    MENU_COLUMNS => self.panel_action(Action::CycleColumns),
                    MENU_JUMP => self.panel_action(Action::FileJump),
                    MENU_DIRJUMP => self.panel_action(Action::DirJump),
                    MENU_JOBS => self.open_job_list(),
                    MENU_ALIASES => self.panel_action(Action::Aliases),
                    MENU_FAILURES => self.panel_action(Action::FailureLog),
                    MENU_PALETTE => {
                        self.panel_action(Action::CommandPalette);
                        // the Enter that chose it may be held: it must not
                        // run the first row
                        self.palette_guard_until = Some(Instant::now() + self.palette_settle);
                    }
                    MENU_PURGE => self.panel_action(Action::DeletePermanent),
                    MENU_PLACES => self.panel_action(Action::Locations),
                    MENU_SUBSHELL => self.panel_action(Action::Subshell),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn handle_screen_key(&mut self, key: KeyEvent) {
        let action = self.settings.keymap.lookup(Context::Viewer, &key);
        let Some(scr) = self.screen.as_mut() else {
            return;
        };
        let close = if scr.is_modal() {
            scr.help_key(&key, action)
        } else {
            action.is_some_and(|a| scr.apply(a))
        };
        if close {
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

    /// A front end that knows its font (the GUI) says what `icons = auto`
    /// means: `Some(true)` on, `Some(false)` off. `None` (the default) asks the
    /// terminal. Call before [`App::configure`].
    pub fn set_auto_icons(&mut self, auto: Option<bool>) {
        self.icons_auto = auto;
    }

    /// For a front end that has no terminal (the window): ssh is to log in
    /// without asking first, and only where it cannot the box opens for it.
    pub fn log_in_without_a_terminal(&mut self) {
        self.batch_login = true;
    }

    /// Drop what was to be copied by way of a terminal, for a front end that
    /// has none. Returns whether there was any; the status line then says
    /// `why`.
    pub fn drop_osc52(&mut self, why: &str) -> bool {
        let any = !self.osc_out.is_empty();
        self.osc_out.clear();
        if any {
            self.status = Some(why.to_string());
        }
        any
    }

    /// Decide whether the lists show icons for the current `icons` setting.
    /// `auto` reads Windows Terminal's settings file, so this is only for
    /// startup (before the first draw); a reload resolves it on the
    /// background runner and carries the result.
    fn apply_icons(&mut self) {
        self.icons_on =
            resolve_icons_with(self.icons_resolve, self.icons_auto, self.settings.icons);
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
        let ended = self.ends_choice(&event);
        let changed = match self.drags(&event) {
            Some(changed) => changed,
            None => self.take_event(event),
        };
        ended | changed
    }

    fn take_event(&mut self, event: Event) -> bool {
        if let Some(changed) = self.box_event(&event) {
            return changed;
        }
        match event {
            // a modifier let go is a release the key list needs to see
            Event::Key(key)
                if key.kind != KeyEventKind::Release
                    || matches!(key.code, KeyCode::Modifier(_)) =>
            {
                // (the next question may look the same: it is another one)
                let moves = matches!(
                    key.code,
                    KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab
                );
                if self.dialog.is_some() && !moves {
                    self.forget_places();
                }
                self.handle_key(key);
                true
            }
            // (nothing else is done with these, but they are the user's)
            Event::Paste(text) => {
                self.last_input = Some((self.mono)());
                // (asked for only while the shell is typed into)
                self.cancel_cd_on_click() | self.shell_paste(&text)
            }
            Event::Mouse(m)
                if matches!(
                    m.kind,
                    MouseEventKind::Down(_)
                        | MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollDown
                        | MouseEventKind::ScrollLeft
                        | MouseEventKind::ScrollRight
                ) =>
            {
                self.last_input = Some((self.mono)());
                self.cancel_cd_on_click() | self.mouse(m)
            }
            // a key let go is activity too: a red question counts it
            Event::Key(key) => {
                self.window_key_released(key.code);
                self.note_release();
                false
            }
            Event::Resize(..) => true,
            Event::FocusGained => {
                self.note_return();
                false
            }
            // no release will come for what was held: the bar goes plain
            Event::FocusLost => {
                self.release_modifiers();
                true
            }
            _ => false,
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Release && !matches!(key.code, KeyCode::Modifier(_)) {
            self.last_input = Some((self.mono)());
            if key.code != KeyCode::Esc {
                self.drop_esc_hint();
            }
        }
        // (a modifier alone does nothing yet)
        let cancelled = key.kind != KeyEventKind::Release
            && !matches!(key.code, KeyCode::Modifier(_))
            && !self.fail_box_takes(&key)
            && self.cancel_cd_on_input();
        self.handle_user_key(key);
        self.git_question_waits();
        self.keep_tool_size();
        if cancelled {
            self.say_cd_cancelled();
        }
    }

    fn handle_user_key(&mut self, key: KeyEvent) {
        // the keyboard protocol reports some keys otherwise than the old way
        // did: bring them to the old form here, once
        // Ctrl+M/I/[ are Enter/Tab/Esc unless the user bound the chord (a
        // text field has no commands: there they stay Enter/Tab/Esc)
        let held_mods = key.modifiers;
        // Ctrl/Alt with a jamo from the Korean input source
        let key = self.hangul_chord(key);
        let key = if self.typing_text() || !self.bound_here(&key) {
            crate::key_hints::legacy_ctrl(key)
        } else {
            key
        };
        let key = crate::key_hints::shifted(key);
        let key = if self.typing_text() {
            crate::key_hints::altgr_text(key)
        } else {
            key
        };
        if self.hint_key(&key, held_mods) {
            return;
        }
        self.note_held(key.code);
        if self.window_key_still_down(key.code) {
            return;
        }
        self.keys_seen += 1;
        self.settle_splash();
        if self.splash.is_some() {
            match crate::splash::key_use(&key) {
                crate::splash::KeyUse::Ignore => return,
                crate::splash::KeyUse::Swallow => {
                    self.splash = None;
                    return;
                }
                crate::splash::KeyUse::Pass => self.splash = None,
            }
        }
        // also a key the box below takes is one between two closes
        self.close_again_quits = None;
        if self.fail_box_key(&key) || self.hangul_notice_key(&key) {
            return;
        }
        self.sync_filter();
        let was_asking = self.quit_asking();
        self.handle_key_inner(key);
        self.uncover_input(key.code);
        // a plain letter (`q`) opened the quit question while jobs run or
        // wait: what is typed next must not answer it
        if !was_asking
            && self.quit_asking()
            && matches!(key.code, KeyCode::Char(_))
            && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && self.quit_cuts_short()
            && !self.ask_guard.is_zero()
        {
            self.quit_guard = Some((self.mono)() + self.ask_guard);
        }
        self.sync_filter();
        self.track_history();
        self.sync_leader();
        // Any overlay opened by this key supersedes a pending text probe.
        if self.dialog.is_some()
            || self.screen.is_some()
            || self.viewer.is_some()
            || self.follow_full()
            || self.tool_window().is_some()
            || self.cron_form.is_some()
            || self.git_write.form.is_some()
            || self.menu.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.palette.is_some()
            || self.dir_jump.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
        {
            self.invalidate_probe();
        }
    }

    /// A key arrived: is it still the one that answered a job's question?
    fn note_held(&mut self, code: KeyCode) {
        self.ask_repeat = false;
        // another key in between: it was let go
        let Some(held) = self.ask_held.take().filter(|h| h.code == code) else {
            return;
        };
        self.ask_held = held.again((self.mono)());
        self.ask_repeat = self.ask_held.is_some() && !self.ask_guard.is_zero();
    }

    /// Still the key that closed the pane beside the files, not let go since?
    fn side_closer_held(&mut self, code: KeyCode) -> bool {
        let held = self.side_closer.take().filter(|h| h.code == code);
        self.side_closer = held.and_then(|h| h.again((self.mono)()));
        self.side_closer.is_some()
    }

    fn handle_key_inner(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        // no clock here: the first repeat of a held key can be a second away
        if key.kind == KeyEventKind::Repeat && self.held_no == Some(key.code) {
            return;
        }
        self.held_no = None;
        if self.side_closer_held(key.code) {
            return;
        }
        if self.tool_jobs_key(&key) {
            // a key all the same: the job just confirmed waits for a pause too
            self.ask_fresh = None;
            return;
        }
        if self.leader.is_some() && self.leader_key(key) {
            return;
        }
        if let Some(until) = self.esc_guard.take() {
            let now = (self.mono)();
            let esc = key.code == KeyCode::Esc
                && !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
            // (in a dialog too: what the quit question covered may be back)
            if esc && now < until {
                self.esc_guard = Some(now + self.ask_guard);
                return;
            }
        }
        if self.dialog.is_none() {
            self.ask_fresh = None;
        }
        if self.palette_guard_drops(&key) {
            return;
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
        if self.quit_block.is_open() {
            self.quit_block_key(key);
            return;
        }
        if self.jobwin.is_open() {
            self.job_window_key(key);
            return;
        }
        if self.server_ui.form.is_some() {
            self.handle_server_form_key(key);
            return;
        }
        if self.git_write.form.is_some() {
            self.handle_commit_form_key(key);
            return;
        }
        if self.cron_form.is_some() {
            self.handle_cron_form_key(key);
            return;
        }
        // drawn over everything but a dialog, so it takes keys before the rest
        if self.palette.is_some() {
            self.handle_palette_key(key);
            return;
        }
        if self.job_list.is_some() {
            self.handle_job_list_key(key);
            return;
        }
        if self.alias_view.is_some() {
            self.handle_alias_key(key);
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
        if self.jump.is_some() {
            self.handle_jump_key(key);
            return;
        }
        if self.dir_jump.is_some() {
            self.handle_dir_jump_key(key);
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
        if self.cleanup.is_some() {
            self.handle_cleanup_key(key);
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
        if self.pane_help_key(&key) {
            return;
        }
        if self.follow_takes_keys() {
            self.handle_follow_key(key);
            return;
        }
        if self.follow_focus_key(&key) || self.monitor_focus_key(&key) {
            return;
        }
        // a tool window takes all keys until it is closed
        if let Some(kind) = self.tool_window() {
            self.handle_tool_key(kind, key);
            return;
        }
        if self.shell_takes_keys() {
            self.handle_shell_key(key);
            return;
        }
        if self.shell_focus_key(&key) {
            return;
        }
        if self.trash_views[self.active].is_some() {
            self.handle_trash_key(key);
            return;
        }
        let Some(action) = self.settings.keymap.lookup(Context::Panel, &key) else {
            if !self.open_leader(&key, Context::Panel) {
                self.hint_unbound(&key, Context::Panel);
            }
            return;
        };
        self.panel_action(action);
    }

    /// Stop at once for a signal (SIGTERM, SIGHUP, SIGINT): like a quit key
    /// without the question, and the shell does not follow.
    pub fn terminate(&mut self) {
        self.quit(false);
    }

    /// Stop the app; `cd` = the shell should follow the active panel.
    fn quit(&mut self, cd: bool) {
        // nothing may start from here on (`pump_queue`); the waiting jobs are
        // dropped and the running one is told to stop, so it cleans up a
        // partial file instead of being cut off (`quit_jobs` waits for it);
        // a question it waits on is answered "cancel"
        self.quitting = true;
        self.stop_update_check();
        self.queue.drop_waiting();
        self.quit_finder();
        self.cd_on_exit = cd;
        self.running = false;
        self.quit_block.close();
        self.close_tool_log();
        self.drop_shells();
        if let Some(job) = self.job.as_mut() {
            job.handle.cancel();
            job.cancelling = true;
        }
        if let Some(pk) = self.pack.as_ref() {
            pk.cancel.store(true, Ordering::Relaxed);
        }
        if let Some(pm) = self.perm.as_ref() {
            pm.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The quit question is open: nothing may take over the terminal now.
    fn quit_asking(&self) -> bool {
        matches!(self.dialog, Some((_, PendingAction::Quit { .. })))
    }

    /// Queued edit / shell / run / monitor / ssh-password work may take the
    /// terminal: not while the quit question, the window of a refused quit
    /// or update, or "cancel all?" is open, not while a tool window is being
    /// typed in or asks, and never once the app is stopping (the main loop
    /// would run it in the pass that ends it).
    /// None of that work is something the window waits for.
    fn terminal_free(&self) -> bool {
        self.staying() && !self.tool_busy() && !self.box_is_open()
    }

    /// Running, and no question about leaving is up.
    fn staying(&self) -> bool {
        self.running
            && !self.quit_asking()
            && !self.quit_block.is_open()
            && !self.cancel_all_asking()
    }

    /// "Cancel all and quit?" is open.
    fn cancel_all_asking(&self) -> bool {
        matches!(self.dialog, Some((_, PendingAction::CancelAllQuit { .. })))
    }

    /// The person is on the way out, so no job may start: "cancel all and
    /// quit" is asked or waits for its jobs, or "end by force?" is up.
    fn leaving(&self) -> bool {
        self.quit_block.cancelling_all()
            || self.cancel_all_asking()
            || matches!(
                self.dialog,
                Some((Dialog::Choice { .. }, PendingAction::Quit { .. }))
            )
    }

    /// The exit wait: one pass for everything quitting stopped.
    ///
    /// One deadline for the lot: the file job (see [`quit_job`](Self::quit_job),
    /// which prints how it ended) and a running delete, which cannot be
    /// stopped and is waited for within the same limit. Each problem is said
    /// once. `false` = something did not end cleanly (exit non-zero).
    pub fn quit_jobs(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let end = Instant::now() + timeout;
        // before the waits: what ends during them is said by its own line
        self.say_waiting_failures(err);
        self.finish_shells();
        self.stop_list_readers(end);
        // (it tidies up while the others are waited for)
        self.stop_git_write();
        let left = end.saturating_duration_since(Instant::now());
        let clean = self.quit_job(left, err);
        let left = end.saturating_duration_since(Instant::now());
        let clean = self.quit_pack(left.max(PERM_STOP_MIN), err) && clean;
        let left = end.saturating_duration_since(Instant::now());
        // the file job may have used it all up; a moment is enough to stop
        let clean = self.quit_perm(left.max(PERM_STOP_MIN), err) && clean;
        let clean = self.quit_git_write(end, err) && clean;
        let over = self.finish_jobs_by(end);
        // what else failed during the waits
        self.say_waiting_failures(err);
        let problems = std::mem::take(&mut self.quit_problems);
        let clean = clean && problems.is_empty();
        for p in &problems {
            let _ = writeln!(
                err,
                "hdir: {}",
                crate::compare_view::sanitize(&p.replace('\n', " "))
            );
        }
        let mut told = problems;
        if over {
            self.record_ending(told);
            return clean;
        }
        // the file job's own timeout message is already out; a delete that
        // is still going gets its line
        if (self.task_job.is_some() && self.task.is_some()) || self.remote_deleting() {
            let left = format!(
                "{}: {}",
                crate::tr!("작업이 끝나기 전에 종료함", "quit before a job ended"),
                crate::i18n::t(
                    "삭제가 일부만 끝났을 수 있음",
                    "a delete may be only partly done"
                )
            );
            let _ = writeln!(err, "hdir: {left}");
            told.push(left);
        }
        self.record_ending(told);
        false
    }

    /// Stop an archive being made, wait up to `timeout` for it, and say on
    /// `err` how it ended unless it was all done. `false` = it failed, left
    /// something out, or was still going.
    fn quit_pack(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let Some(pk) = self.pack.take() else {
            return true;
        };
        pk.cancel.store(true, Ordering::Relaxed);
        let end = match pk.rx.try_recv() {
            Err(TryRecvError::Empty) => {
                let secs = timeout.as_millis().div_ceil(1000);
                let _ = writeln!(
                    err,
                    "hdir: {}",
                    crate::tr!(
                        "압축이 멈추기를 기다리는 중 (최대 {secs}초)…",
                        "waiting up to {secs} s for the archive to stop…"
                    )
                );
                pk.rx.recv_timeout(timeout)
            }
            Err(TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
            Ok(r) => Ok(r),
        };
        let (text, clean) = match end {
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let dest = crate::platform::shown(&pk.dest);
                let text = crate::tr!(
                    "압축이 아직 끝나지 않음: {dest} (만들어지지 않았을 수 있고, 같은 폴더에 임시 파일 .tmp*이 남을 수 있음)",
                    "the archive is not finished yet: {dest} (it may not be made, and a .tmp* file may be left beside it)"
                );
                (text, false)
            }
            end => {
                let (state, text) = pack_ending(end.ok(), &pk.dest);
                match state {
                    tasks::State::Done => return true,
                    state => (text, state == tasks::State::Cancelled),
                }
            }
        };
        let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(&text));
        if !clean {
            let failure = Failure::new(pack_failed_title(), text, Vec::new());
            self.record_failure(&fail_glue::about(failure, &[pk.dest], ""));
        }
        clean
    }

    /// Stop a permission or owner change, wait up to `timeout` for it, and
    /// say on `err` how it ended unless it was all done. `false` = it failed
    /// or was still going.
    fn quit_perm(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let Some(pm) = self.perm.take() else {
            return true;
        };
        pm.cancel.store(true, Ordering::Relaxed);
        let end = match pm.rx.try_recv() {
            Err(TryRecvError::Empty) => {
                let secs = timeout.as_millis().div_ceil(1000);
                let _ = writeln!(
                    err,
                    "hdir: {}",
                    crate::tr!(
                        "권한·소유자 변경이나 링크 만들기가 멈추기를 기다리는 중 (최대 {secs}초)…",
                        "waiting up to {secs} s for the permission change or link to stop…"
                    )
                );
                pm.rx.recv_timeout(timeout)
            }
            Err(TryRecvError::Disconnected) => Err(mpsc::RecvTimeoutError::Disconnected),
            Ok(r) => Ok(r),
        };
        let (text, clean) = match end {
            Ok(Ok(PermEnd::Done(_))) => return true,
            Ok(Ok(PermEnd::Cancelled(m))) => (m, true),
            Ok(Ok(PermEnd::Partial { text, .. })) => (text, false),
            Ok(Err(e)) => (e, false),
            Err(mpsc::RecvTimeoutError::Timeout) => (
                crate::tr!(
                    "권한·소유자 변경이나 링크 만들기가 아직 끝나지 않음: 일부만 되었을 수 있고, 서버에서 하던 작업은 서버에서 계속될 수 있음",
                    "the permission change or link is still running: it may be only partly done, and work on a server may go on there"
                ),
                false,
            ),
            Err(mpsc::RecvTimeoutError::Disconnected) => (
                crate::tr!(
                    "권한/소유자 작업이 비정상 종료됨",
                    "Permission/owner worker stopped unexpectedly"
                ),
                false,
            ),
        };
        // one line for each item, as for a waiting box
        let mut lines = text.lines();
        let head = lines.next().unwrap_or_default();
        let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(head));
        let mut rows: Vec<String> = lines.map(str::to_string).collect();
        if !clean && let Ok(mut log) = self.perm_failed.lock() {
            rows.append(&mut log);
        }
        fail_glue::say_rows(err, rows.iter().map(String::as_str));
        if !clean {
            let title = fail_glue::perm_failed_title();
            self.record_failure(&Failure::new(title, head, rows));
        }
        clean
    }

    /// After the terminal is back: ask the job to stop (again) and wait up to
    /// `timeout` for it to clean up its temporary files. Says so on `err`
    /// when it really waits, and prints what went wrong (it may name a
    /// `.hdir-bak-*` file holding an original). `false` = the job was still
    /// running or ended with an error, and the process should exit non-zero.
    pub fn quit_job(&mut self, timeout: Duration, err: &mut dyn std::io::Write) -> bool {
        let Some(job) = self.job.as_ref() else {
            return true;
        };
        job.handle.cancel();
        let (id, kind) = (job.id, job.kind);
        if !job.handle.is_finished() {
            let secs = timeout.as_millis().div_ceil(1000);
            let _ = writeln!(
                err,
                "hdir: {}",
                crate::tr!(
                    "파일 작업이 멈추기를 기다리는 중 (최대 {secs}초)…",
                    "waiting up to {secs} s for the file job to stop…"
                )
            );
        }
        let start = Instant::now();
        while !job.handle.is_finished() {
            // (one that answers does so long before this)
            if start.elapsed() >= timeout / 2 {
                job.handle.finder().cut();
            }
            if start.elapsed() >= timeout {
                let why = if kind == JobKind::Delete {
                    crate::i18n::t(
                        "영구 삭제가 아직 진행 중: 일부는 이미 지워졌고 나머지는 남아 있을 수 있음",
                        "the permanent delete is still running: some items are already gone and the rest may be left"
                    )
                    .to_string()
                } else {
                    crate::tr!(
                        "파일 작업이 아직 끝나지 않음: 임시 파일(.hdir-tmp-*, .hdir-bak-*, 서버의 .hdir-xfer.*)이 남을 수 있고, 옮기던 항목이 그 안에 있을 수 있음",
                        "the file job is still running: temporary files (.hdir-tmp-*, .hdir-bak-*, .hdir-xfer.* on the server) may be left, and an item being moved may be in them"
                    )
                };
                let _ = writeln!(err, "hdir: {why}");
                self.record_quit_running(id, &why);
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut clean = true;
        for ev in job.handle.try_events() {
            if let JobEvent::Finished { report } = ev {
                let (lines, ok) = quit_report(&report, kind);
                clean &= ok;
                for l in lines {
                    let _ = writeln!(err, "hdir: {l}");
                }
                self.record_quit_job((id, kind), &report, ok);
            }
        }
        clean
    }

    /// Rebuild the open quit question from what runs now (same `cd`), so its
    /// warning is true when it is answered. An unchanged one keeps the button
    /// the person moved to.
    fn refresh_quit_question(&mut self) -> bool {
        let Some((_, PendingAction::Quit { cd, ctx })) = self.dialog else {
            return false;
        };
        let fresh = self.quit_dialog(cd, ctx);
        let text = |d: &Dialog| match d {
            Dialog::Confirm { message, .. } => Some((false, message.clone())),
            Dialog::Choice { message, .. } => Some((true, message.clone())),
            Dialog::Input { .. } => None,
        };
        let old = self.dialog.as_ref().and_then(|d| text(&d.0));
        let new = text(&fresh.0);
        if old == new {
            return false;
        }
        // the red one's Enter cancels, the plain one's quits: no key on its
        // way may answer the new one
        let turned_plain = old.is_some_and(|o| o.0) && new.is_some_and(|n| !n.0);
        if turned_plain && !self.ask_guard.is_zero() {
            self.quit_guard = Some((self.mono)() + self.ask_guard);
        }
        self.dialog = Some(fresh);
        true
    }

    /// A quit key. While a job runs it is refused (HDIR-337); else stop at
    /// once when `confirm_quit` is off, or ask.
    fn quit_or_ask(&mut self, cd: bool, ctx: Context) {
        self.quit_guard = None;
        if self.quit_refused() {
            return self.refuse_quit(cd, ctx);
        }
        self.quit_block.close();
        // quitting under a job that does not stop is always asked, whatever
        // `confirm_quit` says (HDIR-214)
        if self.settings.confirm_quit || self.quit_cuts_short() {
            self.dialog = Some(self.quit_dialog(cd, ctx));
        } else {
            self.quit(cd);
        }
    }

    /// Is there a job that has to end before the program is replaced or the
    /// terminal is given away? The panel shell goes on through both.
    fn jobs_run(&self) -> bool {
        self.blockers().iter().any(|b| !b.is_shell())
    }

    /// Is there work that quitting would cut short ([`App::blockers`])?
    fn quit_cuts_short(&self) -> bool {
        !self.blockers().is_empty()
    }

    /// "Quit hdir?"; where quitting would cut something short (it is only
    /// reached once that hangs, HDIR-337) a red "end by force?" that names
    /// it, Cancel chosen. The wording follows what really happens:
    /// a job is cancelled and `main` waits up to 5 s for it to clean up;
    /// uploads get up to 10 s and the edited copy of what did not arrive is
    /// kept; a task that changes something is not waited for. A listing or a
    /// reload loses nothing and is not mentioned.
    fn quit_dialog(&self, cd: bool, ctx: Context) -> (Dialog, PendingAction) {
        let t = crate::i18n::t;
        let cut = self.cut_short_lines();
        let title = t("종료", "Quit");
        let dialog = if cut.is_empty() {
            Dialog::confirm(title, vec![t("hdir를 끝낼까요?", "Quit hdir?").to_string()]).wrapped()
        } else {
            let question = t(
                "작업이 멈추지 않습니다. hdir를 강제로 끝낼까요?",
                "A job has not stopped. End hdir by force?",
            );
            // wrapped here: a red question cuts a long line in the middle
            let room = self.question_width();
            let mut lines = vec![question.to_string()];
            // rounded up: it says "up to"
            let secs = self.longest_quit_wait().as_millis().div_ceil(1000);
            if secs > 0 {
                let line = crate::tr!(
                    "끝내기까지 최대 {secs}초 걸립니다",
                    "Quitting may take up to {secs} s"
                );
                lines.extend(crate::dialog::wrap_line(&line, room));
            }
            lines.extend(cut.iter().flat_map(|l| crate::dialog::wrap_line(l, room)));
            Dialog::danger_choice(title, lines, t("강제 종료", "Force"), t("취소", "Cancel"))
        };
        (dialog, PendingAction::Quit { cd, ctx })
    }

    /// The waits of the quit steps that would have something to wait for,
    /// added up: saving the settings, `--cwd-file`, zoxide, saving the ssh
    /// config, stopping the jobs, the uploads.
    fn longest_quit_wait(&self) -> Duration {
        let jobs = self.job.is_some()
            || self.pack.is_some()
            || self.perm.is_some()
            || self.git_write.writes()
            || (self.task_job.is_some() && self.task.is_some())
            || self.remote_deleting();
        let ending = crate::startup::longest_end_wait(
            self.config_dir.is_some(),
            self.writes_cwd_file,
            self.settings.dir_jump.update_zoxide,
        );
        [
            (self.server_ui.saving(), crate::startup::SERVER_SAVE_WAIT),
            (jobs, crate::startup::JOBS_WAIT),
            (self.has_uploads(), FORCED_UPLOAD_WAIT),
        ]
        .into_iter()
        .filter_map(|(waits, wait)| waits.then_some(wait))
        .sum::<Duration>()
            + ending
    }

    /// What quitting now would cut short, one line each; empty when nothing.
    fn cut_short_lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(title) = self.boxed_program() {
            lines.push(crate::tr!(
                "실행 중인 프로그램을 끝냄: {title}",
                "ending the program that runs: {title}"
            ));
        }
        if self.git_write.writes() {
            lines.push(
                crate::i18n::t(
                    "git이 저장소를 바꾸는 중입니다. 끝내면 멈추고 최대 5초 기다립니다.",
                    "git is changing the repository. Quitting stops it and waits up to 5 seconds.",
                )
                .into(),
            );
        }
        if self.cron_writing() {
            lines.push(
                crate::i18n::t(
                    "예약 작업을 crontab에 쓰는 중입니다. 끝내면 저장되지 않았거나 결과를 확인하지 못할 수 있습니다.",
                    "A scheduled job is being written to the crontab. Quitting may leave it unsaved or unconfirmed.",
                )
                .into(),
            );
        }
        if self.server_ui.saving() {
            lines.push(
                crate::i18n::t("ssh 설정을 저장하는 중", "The ssh config is being saved").into(),
            );
        }
        let (running, waiting) = (
            self.queue.running().is_some() as usize,
            self.queue.waiting(),
        );
        if running + waiting > 0 {
            lines.push(crate::tr!(
                "실행 중 {running}개, 대기 {waiting}개 작업이 있음",
                "running {running}, waiting {waiting}"
            ));
            if waiting > 0 {
                lines.push(
                    crate::i18n::t(
                        "대기 중인 작업은 실행되지 않고 버려집니다.",
                        "The waiting jobs are dropped and will not run.",
                    )
                    .into(),
                );
            }
        }
        if self.task_job.is_some() && self.task.is_some() {
            // a delete has no way to stop part-way
            lines.push(
                crate::i18n::t(
                    "실행 중인 삭제는 중간에 멈출 수 없어 일부만 끝날 수 있습니다.",
                    "A running delete cannot be stopped part-way: only some items may be done.",
                )
                .into(),
            );
        } else if self
            .task
            .as_ref()
            .is_some_and(|t| matches!(t.kind, BgKind::TrashPurge { .. }))
        {
            lines.push(
                crate::i18n::t(
                    "휴지통 비우기(영구 삭제)가 진행 중입니다. 끝내면 일부만 지워질 수 있고, 지운 항목은 되돌릴 수 없습니다.",
                    "Emptying the trash (deleting for good) is running. Quitting may leave it part-way; what it deleted cannot be brought back.",
                )
                .into(),
            );
        } else if self
            .task
            .as_ref()
            .is_some_and(|t| t.kind.changes_something())
        {
            lines.push(
                crate::i18n::t(
                    "백그라운드 작업이 진행 중입니다. 끝내면 끝까지 실행되지 않을 수 있습니다.",
                    "A background task is running. Quitting may stop it before it is done.",
                )
                .into(),
            );
        }
        if self.job.as_ref().is_some_and(|j| j.kind == JobKind::Delete) {
            lines.push(
                crate::i18n::t(
                    "영구 삭제가 진행 중입니다. 끝내면 취소하고 최대 5초 기다립니다. 이미 지운 항목은 되돌릴 수 없습니다.",
                    "A permanent delete is running. Quitting cancels it and waits up to 5 seconds; what it has already deleted cannot be brought back.",
                )
                .into(),
            );
        } else if self.job.is_some() {
            lines.push(
                crate::i18n::t(
                    "파일 작업이 진행 중입니다. 끝내면 작업을 취소하고 정리를 최대 5초 기다립니다. 이미 처리한 파일은 되돌아가지 않으며, 서버 안에서 옮기는 작업은 서버에서 계속될 수 있습니다.",
                    "A file job is running. Quitting cancels it and waits up to 5 seconds for it to clean up; what it has already done is not undone, and a move inside one server may go on there.",
                )
                .into(),
            );
        }
        if self.pack.is_some() {
            lines.push(
                crate::i18n::t(
                    "압축 파일을 만드는 중입니다. 끝내면 취소하고 최대 5초 기다립니다.",
                    "An archive is being made. Quitting cancels it and waits up to 5 seconds.",
                )
                .into(),
            );
        }
        if self.perm.is_some() {
            lines.push(
                crate::i18n::t(
                    "권한·소유자를 바꾸거나 링크를 만드는 중입니다. 끝내면 멈추도록 요청하고 최대 5초 기다립니다. 이미 바꾼 항목은 되돌아가지 않으며, 서버에서 하는 작업은 서버에서 계속될 수 있습니다.",
                    "Permissions or owners are being changed, or a link is being made. Quitting asks it to stop and waits up to 5 seconds; what it has already changed is not undone, and work on a server may go on there.",
                )
                .into(),
            );
        }
        if self.has_uploads() {
            lines.push(
                crate::i18n::t(
                    "수정한 원격 파일을 올리는 중입니다. 끝내면 최대 10초 기다리고, 못 올린 파일은 수정한 복사본을 남깁니다.",
                    "Edited remote files are uploading. Quitting waits up to 10 seconds and keeps the edited copy of any that did not arrive.",
                )
                .into(),
            );
        }
        lines
    }

    /// A close that no question can follow (the window cannot be drawn): say
    /// on `err` what the question would have said, then stop like a quit. The
    /// shell follows as chosen. Waiting jobs must not start unseen while the
    /// exit waits for the running one.
    pub fn quit_unasked(&mut self, err: &mut dyn std::io::Write) {
        if !self.running {
            return;
        }
        let cut = self.cut_short_lines();
        if !cut.is_empty() {
            let why = crate::tr!(
                "창을 그릴 수 없어 묻지 않고 끝냄",
                "quitting without asking: the window cannot be drawn"
            );
            for line in std::iter::once(why).chain(cut) {
                let _ = writeln!(err, "hdir: {line}");
            }
        }
        self.quit(self.cd_on_exit);
    }

    /// Stop everything now (the app is going down on an error).
    pub fn abort_jobs(&mut self) {
        self.quit(false);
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
        self.finish_jobs_by(Instant::now() + timeout)
    }

    fn finish_jobs_by(&mut self, end: Instant) -> bool {
        #[cfg(test)]
        {
            self.finish_by = Some(end);
        }
        let start = Instant::now();
        // the others may have used it all up; a moment is enough to cut the
        // Finder off and to take in what it did
        let end = match self.finder {
            Some(_) => end.max(start + PERM_STOP_MIN),
            None => end,
        };
        let half = start + end.saturating_duration_since(start) / 2;
        loop {
            if Instant::now() >= half {
                self.cut_finder();
            }
            // a running delete cannot be stopped (but for the Finder, on a
            // Mac): it is waited for, within the same limit, and its end is
            // taken in
            if self.task_job.is_some() || self.remote_deleting() {
                self.tick_task();
            }
            let job_over = self.job.as_ref().is_none_or(|j| j.handle.is_finished());
            let delete_over =
                (self.task_job.is_none() || self.task.is_none()) && !self.remote_deleting();
            if job_over && delete_over {
                return true;
            }
            if std::time::Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A delete on a server is under way (it is not a job of the queue).
    fn remote_deleting(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|t| matches!(t.kind, BgKind::RemoteDelete { .. }))
    }

    // ---- aliases ----

    /// Alt+A: the aliases popup.
    fn open_aliases(&mut self) {
        self.status = None;
        self.alias_view = Some(crate::alias_view::AliasView::open(0));
    }

    fn handle_alias_key(&mut self, key: KeyEvent) {
        let page = self.page_height.max(1);
        if self.alias_paste_drops(&key) {
            return;
        }
        let Some(view) = self.alias_view.as_ref() else {
            return;
        };
        let km = &self.settings.keymap;
        if view.form.is_none()
            && km.lookup(Context::Menu, &key).is_none()
            && km.lookup(Context::Panel, &key) != Some(Action::Aliases)
            && self.open_leader(&key, Context::Aliases)
        {
            return;
        }
        let Some(view) = self.alias_view.as_mut() else {
            return;
        };
        let in_form = view.form.is_some();
        let event = view.key(key, &mut self.aliases, &self.settings.keymap, page);
        self.alias_event(event, in_form);
    }

    /// An entry of the aliases' leader menu.
    fn alias_action(&mut self, action: Action) {
        let Some(view) = self.alias_view.as_mut() else {
            return;
        };
        let event = view.act(action, &mut self.aliases);
        self.alias_event(event, false);
    }

    fn alias_event(&mut self, event: crate::alias_view::Event, in_form: bool) {
        use crate::alias_view::Event;
        match event {
            Event::None => {}
            Event::Close => self.alias_view = None,
            Event::Changed => {
                if in_form {
                    self.alias_saved_at = Some((self.mono)());
                }
                self.save_aliases();
            }
            Event::Delete(row) => self.ask_alias_delete(row),
            Event::Cmdline(text) => {
                // nothing runs: the command line only has the name typed
                self.alias_view = None;
                self.status = None;
                self.cmdline = Some(CmdLine::with_text(text));
            }
        }
    }

    /// A paste that fills the form ("gs⏎git status⏎d⏎...") goes on after the
    /// form saved: its remaining keys must not edit, delete or open the
    /// command line from the table. Same idea as the palette guard: a key
    /// within a few ms of the save, or read together with others (`burst`)
    /// shortly after it, was not typed by a person. Esc always gets through.
    fn alias_paste_drops(&mut self, key: &KeyEvent) -> bool {
        let Some(at) = self.alias_saved_at else {
            return false;
        };
        let since = (self.mono)().saturating_duration_since(at);
        let fresh = since < self.palette_paste_gap || (self.burst && since < self.palette_settle);
        if !fresh {
            self.alias_saved_at = None;
            return false;
        }
        let drops =
            key.code != KeyCode::Esc && self.alias_view.as_ref().is_some_and(|v| v.form.is_none());
        if drops {
            // each dropped key pushes the end out: a long paste stays dropped
            self.alias_saved_at = Some((self.mono)());
        }
        drops
    }

    /// Delete asks first; Cancel is the highlighted answer.
    fn ask_alias_delete(&mut self, row: usize) {
        let Some(entry) = self.aliases.entries().get(row).cloned() else {
            return;
        };
        let name = crate::search_view::clean(&entry.name);
        let cmd = crate::search_view::clean(&entry.cmd);
        let message = vec![
            crate::tr!(
                "별칭 '{name}'을(를) 삭제할까요?",
                "Delete the alias '{name}'?"
            ),
            format!("= {cmd}"),
        ];
        self.dialog = Some((
            Dialog::danger_choice(
                crate::i18n::t("별칭 삭제", "Delete alias"),
                message,
                crate::i18n::t("삭제", "Delete"),
                crate::i18n::t("취소", "Cancel"),
            )
            .reflow(),
            PendingAction::AliasDelete { name: entry.name },
        ));
    }

    /// The `삭제` answer: the alias is found by name (the list may have moved).
    fn delete_alias(&mut self, name: &str) {
        let Some(row) = self.aliases.entries().iter().position(|e| e.name == name) else {
            return;
        };
        self.aliases.remove(row);
        if let Some(v) = self.alias_view.as_mut() {
            v.clamp(self.aliases.entries().len());
        }
        self.save_aliases();
        if self.status.is_none() {
            self.status = Some(crate::tr!("별칭을 삭제함: {name}", "Alias deleted: {name}"));
        }
    }

    /// Write `aliases.toml` and the three shell files off the UI thread; the
    /// newest list wins and only a failure is reported.
    fn save_aliases(&mut self) {
        if self.aliases_wait() {
            return;
        }
        if self.config_dir.is_none() {
            self.status = Some(
                crate::i18n::t(
                    "설정 폴더를 알 수 없어 별칭을 저장하지 못함",
                    "Aliases not saved: config folder unknown",
                )
                .into(),
            );
            return;
        }
        self.queue_alias_job(true);
    }

    /// Refresh the shell scripts that differ from `aliases.toml` (read again
    /// by the worker when the job runs).
    pub fn queue_alias_regen(&mut self) {
        self.queue_alias_job(false);
    }

    /// Hand the aliases to the worker: `write` saves `aliases.toml` too, else
    /// only the shell files that differ from it are regenerated.
    fn queue_alias_job(&mut self, write: bool) {
        let Some(dir) = self.config_dir.clone() else {
            return;
        };
        if self.alias_saver.is_none() {
            let (tx, rx) = mpsc::channel::<AliasJob>();
            let report = self.spawn_tx.clone();
            let pending = Arc::clone(&self.alias_pending);
            let backup = Arc::clone(&self.alias_backup);
            let known = Arc::clone(&self.alias_known);
            let started = std::thread::Builder::new()
                .name("hdir-aliases".into())
                .spawn(move || {
                    while let Ok(mut job) = rx.recv() {
                        let mut taken = 1;
                        if !job.write {
                            if let Err(e) = crate::aliases::regenerate_from_disk(&job.dir) {
                                let _ = report.send(crate::tr!(
                                    "별칭 스크립트 갱신 실패: {e}",
                                    "Aliases scripts not updated: {e}"
                                ));
                            }
                            pending.fetch_sub(taken, Ordering::SeqCst);
                            continue;
                        }
                        while let Ok(newer) = rx.try_recv() {
                            job = newer;
                            taken += 1;
                        }
                        // a file that could not be read, or that another
                        // window changed, is copied aside before this save
                        // replaces it; no copy, no save
                        let broken = backup.swap(false, Ordering::SeqCst);
                        let seen = known.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        match crate::aliases::keep_before_save(&job.dir, seen.as_deref(), broken) {
                            Ok(Some(crate::aliases::Kept::Broken(name))) => {
                                let _ = report.send(crate::tr!(
                                    "별칭 파일을 읽지 못해 {name}으로 보관함",
                                    "aliases.toml could not be read; kept as {name}"
                                ));
                            }
                            Ok(Some(crate::aliases::Kept::Changed(name))) => {
                                let _ = report.send(crate::tr!(
                                    "다른 hdir 창이 바꾼 별칭 파일을 {name}으로 보관함",
                                    "aliases.toml was changed by another window; kept as {name}"
                                ));
                            }
                            Ok(None) => {}
                            Err(e) => {
                                backup.store(true, Ordering::SeqCst);
                                let _ = report.send(crate::tr!(
                                    "별칭을 저장하지 않음: 기존 파일을 보관할 수 없음 ({e})",
                                    "Aliases not saved: the existing file could not be kept ({e})"
                                ));
                                pending.fetch_sub(taken, Ordering::SeqCst);
                                continue;
                            }
                        }
                        // a few tries: on Windows a reader can briefly
                        // block replacing a file
                        let mut last = Ok(());
                        for attempt in 0..crate::aliases::SAVE_ATTEMPTS {
                            while let Ok(newer) = rx.try_recv() {
                                job = newer;
                                taken += 1;
                            }
                            last = crate::aliases::save_and_export(&job.dir, &job.store);
                            if last.is_ok() {
                                *known.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(crate::aliases::aliases_toml(&job.store));
                                break;
                            }
                            if attempt + 1 < crate::aliases::SAVE_ATTEMPTS {
                                std::thread::sleep(crate::aliases::retry_pause(attempt));
                            }
                        }
                        if let Err(e) = last {
                            // aliases.toml is written first: when only a
                            // shell file failed, it still holds this list
                            if aliases_toml_now(&job.dir, &job.store) {
                                *known.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(crate::aliases::aliases_toml(&job.store));
                            }
                            let _ = report
                                .send(crate::tr!("별칭 저장 실패: {e}", "Aliases not saved: {e}"));
                        }
                        pending.fetch_sub(taken, Ordering::SeqCst);
                    }
                });
            match started {
                Ok(_) => self.alias_saver = Some(tx),
                Err(e) => {
                    self.status = Some(crate::tr!("별칭 저장 실패: {e}", "Aliases not saved: {e}"));
                    return;
                }
            }
        }
        if let Some(tx) = &self.alias_saver {
            self.alias_pending.fetch_add(1, Ordering::SeqCst);
            let job = AliasJob {
                dir,
                store: self.aliases.clone(),
                write,
            };
            if tx.send(job).is_err() {
                self.alias_pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }

    /// Wait (at most `max`) for aliases saves still in flight, before the
    /// program ends. `false` when some did not finish.
    pub fn flush_aliases(&mut self, max: std::time::Duration) -> bool {
        let start = std::time::Instant::now();
        if !self.wait_for_file(start + max, start_glue::Start::aliases_held) {
            return false;
        }
        while self.alias_pending.load(Ordering::SeqCst) > 0 {
            if start.elapsed() >= max {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        true
    }

    /// What the alias commands see of the panels: the values for `{file}`,
    /// `{sel}`, `{dir}`, `{other}` and `{name}`. Real names only; a name
    /// that is not Unicode is a value that cannot be used.
    fn alias_context(&self) -> crate::aliases::ExpandContext {
        use crate::aliases::{ExpandContext, Slot};
        let active = self.active_panel();
        let other = self.other_panel();
        let quote = crate::aliases::quote_for(
            active.location.is_remote(),
            cmdline::shell_kind(&self.shell_path),
        );
        // an archive has no files on disk and no folder to run in
        let on_disk = !active.location.is_archive();
        let entry = active
            .current()
            .filter(|e| on_disk && e.kind != EntryKind::Parent);
        let file = entry.map_or(Slot::Missing, |e| Slot::from_os(&e.os_name));
        let name = entry.map_or(Slot::Missing, |e| {
            Slot::from_os(Path::new(&e.os_name).file_stem().unwrap_or(&e.os_name))
        });
        let selected = if on_disk {
            active
                .entries
                .iter()
                .filter(|e| e.kind != EntryKind::Parent && active.selected.contains(&e.os_name))
                .map(|e| Slot::from_os(&e.os_name))
                .collect()
        } else {
            Vec::new()
        };
        let shown = |p: &Panel| Slot::from_os(crate::platform::shown_path(&p.cwd).as_os_str());
        let dir = if on_disk {
            shown(active)
        } else {
            Slot::Missing
        };
        // the other folder only where it is the same place (this computer,
        // or the same server): anything else is not a path of this shell
        let same_place = matches!(active.location, Location::Local | Location::Remote(_))
            && active.location == other.location;
        let other = if same_place {
            shown(other)
        } else {
            Slot::Missing
        };
        ExpandContext {
            file,
            selected,
            dir,
            other,
            name,
            quote,
        }
    }

    // ---- job list ----

    fn beside_row(&mut self, what: String) -> BesideRow {
        BesideRow {
            id: JobId::MAX - self.next_id(),
            what,
        }
    }

    /// The jobs that run beside the queue, for the list.
    fn beside(&self) -> Vec<tasks::Beside> {
        use tasks::Kind;
        let job = |row: &BesideRow, cancel: &AtomicBool, kind| tasks::Beside {
            id: row.id,
            kind,
            what: row.what.clone(),
            cancelling: cancel.load(Ordering::Relaxed),
        };
        let pack = self.pack.as_ref();
        let perm = self.perm.as_ref();
        let sum = self.checksum.as_ref();
        [
            pack.map(|j| job(&j.row, &j.cancel, Kind::Archive)),
            perm.map(|j| job(&j.row, &j.cancel, Kind::Perm)),
            sum.map(|j| job(&j.row, &j.cancel, Kind::Checksum)),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    /// A job beside the queue is over: list how it ended.
    fn record_beside(
        &mut self,
        row: BesideRow,
        kind: tasks::Kind,
        state: tasks::State,
        note: &str,
    ) {
        self.queue
            .record(row.id, kind, row.what, state, note.into(), 0);
    }

    fn list_ids(&self) -> Vec<(JobId, bool)> {
        tasks::list_ids(&self.queue, &self.beside())
    }

    /// Cancel the job beside the queue that has this id; false when none has.
    fn cancel_beside(&mut self, id: JobId) -> bool {
        use crate::i18n::t;
        let (cancel, told) = if let Some(j) = self.pack.as_ref().filter(|j| j.row.id == id) {
            (&j.cancel, t("압축 취소 중…", "Cancelling archive…"))
        } else if let Some(j) = self.perm.as_ref().filter(|j| j.row.id == id) {
            let told = t("권한/소유자 작업 취소 중…", "Cancelling permission change…");
            (&j.cancel, told)
        } else if let Some(j) = self.checksum.as_ref().filter(|j| j.row.id == id) {
            (&j.cancel, t("체크섬 계산 취소 중…", "Cancelling checksum…"))
        } else {
            return false;
        };
        cancel.store(true, Ordering::Relaxed);
        self.status = Some(told.into());
        true
    }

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
        let rows = self.list_ids();
        let last = rows.len().saturating_sub(1);
        match pos.id.and_then(|id| rows.iter().position(|r| r.0 == id)) {
            Some(i) => i,
            // its job was dropped from the list: stay near, on a finished job
            // if there is one. With none it shows on a live job; the bound id
            // stays, so a Delete there cancels nothing (see `cancel_listed`)
            None => {
                let row = pos.row.min(last);
                match rows.get(row) {
                    Some((_, false)) => rows.iter().rposition(|r| r.1).unwrap_or(row),
                    _ => row,
                }
            }
        }
    }

    fn set_list_row(&mut self, row: usize) {
        let id = self.list_ids().get(row).map(|r| r.0);
        self.job_list = Some(ListPos { id, row });
    }

    /// The row under the list's cursor says why it ended, in the status line.
    fn show_listed_note(&mut self) {
        if self.job_list.is_none() {
            return;
        }
        let row = self.list_row();
        self.status = self
            .list_ids()
            .get(row)
            .and_then(|r| self.queue.get(r.0)?.note.as_deref())
            // it may quote file names, and the status line draws it as it is
            .map(|n| {
                let n: String = n.chars().take(200).collect();
                crate::compare_view::sanitize(&n.replace('\n', " "))
            });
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
        let last = self.list_ids().len().saturating_sub(1);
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
                    .list_ids()
                    .get(cur)
                    .and_then(|r| self.queue.get(r.0))
                    .filter(|j| j.asking && j.state == tasks::State::Running)
                    .map(|j| j.id);
                let on = self.list_ids().get(cur).map(|r| r.0);
                self.close_job_list();
                if let Some(id) = asking {
                    self.ask_wanted = Some(id);
                    self.open_pending_conflict();
                } else if let Some(id) = on {
                    self.show_job_window(id);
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
            // the cursor stays bound to its job: when that one is cleared, no
            // job is chosen and a Delete cancels nothing until a move
            KeyCode::Char('c') if plain => {
                self.queue.clear_finished();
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
        let Some(id) = self.list_ids().get(row).map(|r| r.0) else {
            return;
        };
        // only the job the cursor was put on: not one that took the place of a
        // job dropped from the list, nor one that came into an empty list
        if let Some(pos) = self.job_list.filter(|p| p.id != Some(id)) {
            let told = match pos.id {
                Some(_) => crate::i18n::t(
                    "이미 끝난 작업 (취소할 작업은 ↑↓로 고르세요)",
                    "That job is already over (pick a job to cancel with ↑↓)",
                ),
                None => crate::i18n::t(
                    "취소할 작업을 ↑↓로 고르세요",
                    "Pick a job to cancel with ↑↓",
                ),
            };
            self.status = Some(told.into());
            return;
        }
        self.cancel_job_by_id(id);
    }

    /// Cancel the cleanup's delete when `id` is its job; false when not.
    fn cancel_cleanup(&mut self, id: JobId) -> bool {
        let Some(d) = self.cleanup_delete.as_ref().filter(|d| d.id() == id) else {
            return false;
        };
        d.cancel();
        self.status = Some(crate::i18n::t("취소 중…", "Cancelling…").into());
        true
    }

    /// Cancel the job with this id, waiting or running.
    fn cancel_job_by_id(&mut self, id: JobId) {
        if self.cancel_beside(id) || self.cancel_cleanup(id) || self.cancel_finder(id) {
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

    /// The key table the quit question uses when the close button opens it.
    fn close_context(&self) -> Context {
        if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        }
    }

    /// The window's close button (GUI). Asks like the quit keys; the window
    /// closes once `running` is false. Closing again while the question shows
    /// answers it. Another dialog or text input is never replaced (its state
    /// would be lost): the first request only says so. A second one in a row
    /// quits, or, while jobs run or wait, puts the quit question in its place
    /// (answering "no" brings it back), so the window can always be closed and
    /// no job is cut off unasked.
    pub fn request_quit(&mut self) {
        if self.box_is_open() {
            return self.box_close_asked();
        }
        self.splash = None;
        self.close_hangul_notice();
        match &self.dialog {
            Some((Dialog::Confirm { .. }, PendingAction::Quit { cd, .. })) => {
                let (cd, ctx) = (*cd, self.close_context());
                self.dialog = None;
                self.quit_unless_refused(cd, ctx);
                return;
            }
            // "end by force?" takes its button, not another close
            Some((_, PendingAction::Quit { .. })) => return,
            _ => {}
        }
        if self.quit_refused() {
            self.close_again_quits = None;
            // what is being typed or asked is set aside while the window
            // shows; a job's question stays on top of it
            let stays = matches!(
                self.dialog,
                Some((
                    _,
                    PendingAction::Conflict
                        | PendingAction::ExtractLarge
                        | PendingAction::CancelAllQuit { .. }
                ))
            );
            let typing =
                self.dialog.is_some() || self.cmdline.is_some() || self.filter_input.is_some();
            if !stays && typing && self.under_quit.is_none() {
                self.cover_input();
            }
            self.refuse_quit(self.cd_on_exit, self.close_context());
            return;
        }
        let jobs = self.quit_cuts_short();
        if !self.settings.confirm_quit && !jobs {
            self.quit(self.cd_on_exit);
            return;
        }
        let block = self.close_block(jobs);
        // what blocked the last close may be gone, or have made way for
        // something else, without a key: that close does not count here
        let again = self.close_again_quits.take() == Some(block);
        let blocked = block.dialog.is_some() || block.cmdline || block.filter;
        if !blocked {
            self.quit_or_ask(self.cd_on_exit, self.close_context());
        } else if again {
            if jobs {
                self.cover_input();
                self.quit_or_ask(self.cd_on_exit, self.close_context());
            } else {
                self.quit(self.cd_on_exit);
            }
        } else {
            self.close_again_quits = Some(block);
            self.status = Some(
                if jobs {
                    crate::i18n::t(
                        "열린 창을 먼저 닫으세요. 닫기를 한 번 더 누르면 종료할지 묻습니다",
                        "Close the open window first. Close again to be asked about quitting",
                    )
                } else {
                    crate::i18n::t(
                        "열린 창을 먼저 닫으세요. 닫기를 한 번 더 누르면 바로 종료합니다",
                        "Close the open window first. Close again to quit right away",
                    )
                }
                .into(),
            );
        }
    }

    /// What a close request finds in its way now.
    fn close_block(&self, jobs: bool) -> CloseBlock {
        let action = self.dialog.as_ref().map(|(_, a)| a);
        CloseBlock {
            jobs,
            dialog: action.map(std::mem::discriminant),
            asking: match action {
                Some(PendingAction::Conflict | PendingAction::ExtractLarge) => self.ask_job,
                _ => None,
            },
            cmdline: self.cmdline.is_some(),
            filter: self.filter_input.is_some(),
        }
    }

    /// Set aside what is open, for the quit question to take its place. A
    /// job's question goes back to waiting instead.
    fn cover_input(&mut self) {
        if matches!(
            self.dialog,
            Some((_, PendingAction::Conflict | PendingAction::ExtractLarge))
        ) {
            self.question_back_to_waiting();
        }
        self.under_quit = Some(UnderQuit {
            dialog: self.dialog.take(),
            cmdline: self.cmdline.take(),
            filter: self.filter_input.take(),
        });
    }

    /// The quit question was answered "no": what it covered is back.
    fn uncover_input(&mut self, answered: KeyCode) {
        if self.dialog.is_some() || !self.running {
            return;
        }
        // nor under the window of a refused quit, or what it led to
        if self.quit_block.is_open() || self.jobwin.is_open() || self.job_list.is_some() {
            return;
        }
        if let Some(u) = self.under_quit.take() {
            self.dialog = u.dialog;
            let now = self.mono_ms();
            if let Some((dialog, _)) = &mut self.dialog {
                dialog.shown_again(now);
            }
            self.cmdline = u.cmdline;
            self.filter_input = u.filter;
            self.held_no = Some(answered);
        }
    }

    /// Directory the shell should `cd` to on exit, or `None` (quit without cd).
    pub fn exit_cwd(&self) -> Option<&Path> {
        if !self.cd_on_exit {
            return None;
        }
        if self.active_panel().location.is_remote() {
            // The shell cannot cd to a remote path: use the last local dir.
            return self.local_cwds[self.active]
                .as_deref()
                .and_then(crate::platform::plain_ancestor);
        }
        if let Location::Archive(a) = &self.active_panel().location {
            // the shell cannot cd into an archive: the folder that holds it
            return a.path.parent().and_then(crate::platform::plain_ancestor);
        }
        // a shell reads a plain path: not `foo.` for `foo`, the folder above
        crate::platform::plain_ancestor(self.active_panel().cwd.as_path())
    }

    fn handle_cmdline_key(&mut self, key: KeyEvent) {
        if self.complete_key(key) {
            return;
        }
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
            || self.follow_full()
            || self.tool_window().is_some()
            || self.cron_form.is_some()
            || self.git_write.form.is_some()
            || self.menu.is_some()
            || self.tree.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.palette.is_some()
            || self.dir_jump.is_some()
            || self.alias_view.is_some()
            || self.server_ui.form.is_some()
            || self.compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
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
        // (one the quit question covers is still being typed)
        let covered = self.under_quit.as_ref().and_then(|u| u.filter.as_ref());
        let open = self.filter_input.as_ref().or(covered).map(|f| f.panel);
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
        let hidden = crate::aliases::split_call(cmd, &self.aliases)
            .is_some_and(|(e, _)| crate::aliases::names_other_panel(&e.cmd));
        // an alias is expanded once (its first word); the history keeps what
        // was typed, and the cd / ssh / shell handling below sees the result
        let expanded =
            match crate::aliases::expand_cmdline(cmd, &self.aliases, || self.alias_context()) {
                Ok(e) => e,
                Err(why) => {
                    self.status = Some(why);
                    return;
                }
            };
        let cmd = expanded.as_deref().unwrap_or(cmd);
        // what it acts on is out of sight: show the command before it runs
        if hidden && self.other_panel_hidden() {
            self.ask_alias(cmd);
        } else {
            self.run_expanded(cmd);
        }
    }

    /// The question before an alias runs on the panel that is not shown.
    fn ask_alias(&mut self, cmd: &str) {
        let head = crate::i18n::t("실행할 명령:", "Command to run:");
        let options = [
            crate::i18n::t("실행", "Run"),
            crate::i18n::t("취소", "Cancel"),
        ];
        let mut dialog = Dialog::choice(
            crate::i18n::t("별칭 실행", "Run alias"),
            vec![head.to_string(), crate::search_view::escaped(cmd)],
            options.map(String::from).to_vec(),
        )
        // (the first line is cut, the command wraps: all of it shows)
        .cut_lines(vec![0])
        // what is shown is what runs, its spaces too
        .exact_lines(vec![1])
        // the Enter that sent the line, held or repeated, is no answer
        .guarded(dialog::ALIAS_SETTLE_MS);
        dialog.note_key(self.mono_ms());
        let at = self.panels_at();
        self.dialog = Some((
            dialog,
            PendingAction::RunAlias {
                cmd: cmd.to_string(),
                at,
            },
        ));
    }

    /// Run a command line whose alias, if it was one, is already expanded.
    fn run_expanded(&mut self, cmd: &str) {
        if let Some(lc) = cmdline::parse_location_cmd(cmd) {
            match lc {
                LocationCmd::Local => self.switch_local(self.active),
                LocationCmd::Ssh { host, path } => self.connect_by_line(self.active, &host, path),
                LocationCmd::SshUsage => self.status = Some(ssh_line_error(SshLineError::Usage)),
            }
            return;
        }
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            self.run_remote_command_line(session, cwd, cmd);
            return;
        }
        if let Some(target) = cmdline::parse_cd(cmd, self.home_dir.as_deref()) {
            // (an archive or list panel's `cwd` is no folder: go from the real one)
            let base = self.active_panel().real_cwd();
            self.change_dir_to(&base, &target);
            return;
        }
        if let Err(why) = crate::platform::plain_only(&cwd) {
            // the shell would start in the look-alike folder
            self.status = Some(why);
            return;
        }
        self.pending_shell = Some(ShellJob {
            cmd: Some(cmd.to_string()),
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
                    cmd: Some(cmd.to_string()),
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
                self.spawn_remote_goto(session, cwd, vec![text], false);
            }
        }
    }

    /// `~`: the active panel goes to the home folder, like `:cd ~`. On a
    /// server that is the server's own home; an archive is left for the
    /// local one.
    fn go_home(&mut self) {
        self.status = None;
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            self.run_remote_command_line(session, cwd, "cd ~");
        } else if (self.active_panel().location.is_archive() || self.active_panel().is_list())
            && let Some(home) = self.home_dir.clone()
        {
            self.go_local_dir(self.active, home);
        } else if self.home_dir.as_deref() != Some(cwd.as_path()) {
            // (already there: the selection and the cursor stay)
            self.change_dir_to(&cwd, &CdTarget::Home);
        }
    }

    fn change_dir_to(&mut self, cwd: &Path, target: &CdTarget) {
        // a typed path is looked up on the disk, which may not answer: on a
        // worker. `cd`, `cd ~` and `cd -` read nothing.
        if let CdTarget::Path(p) = target {
            self.cd_to_path(cwd.to_path_buf(), p.clone());
            return;
        }
        let prev = self.prev_dirs[self.active].as_deref();
        match cmdline::resolve_cd(cwd, target, self.home_dir.as_deref(), prev) {
            Ok(dir) => self.cd_enter(self.active, dir),
            Err(e) => self.status = Some(e),
        }
    }

    /// `cd` found its folder.
    fn cd_enter(&mut self, idx: usize, dir: PathBuf) {
        self.invalidate_probe();
        let id = self.next_id();
        let req = self.panels[idx].begin_change_dir(id, dir, None, LoadKind::Enter);
        self.dispatch(idx, req);
    }

    // ---- ssh panels (HDIR-35/43/44) ----

    /// `[[servers]]` merged with `~/.ssh/config` aliases (picker order).
    fn servers(&self) -> Vec<Server> {
        servers::merge(&self.ssh_hosts, &self.settings.config.servers).0
    }

    /// `:ssh [-p port] [-l user] host[:path]`. A name hdir knows is a name,
    /// whatever it looks like.
    fn connect_by_line(&mut self, idx: usize, host: &str, path: Option<String>) {
        let servers = self.servers();
        let known = |name: &str| servers.iter().any(|s| s.name == name);
        if known(host) {
            return self.connect_by_name(idx, host, path);
        }
        let line = match cmdline::parse_ssh_line(host) {
            // (ssh would run the rest on the server, hdir opens a panel)
            Ok(l) if l.server.contains(' ') && !known(&l.server) => Err(SshLineError::Usage),
            line => line,
        };
        match line {
            Ok(line) => {
                let mut server = self.server_named(&line.server);
                server.name = line.name();
                if let Some(user) = &line.user {
                    let host = server
                        .host
                        .rsplit_once('@')
                        .map_or(&*server.host, |(_, h)| h);
                    server.host = format!("{user}@{host}");
                }
                server.port = line.port.or(server.port);
                self.connect_server(idx, server, path);
            }
            Err(e) => self.status = Some(ssh_line_error(e)),
        }
    }

    /// A known server name, else an ssh destination as is.
    fn connect_by_name(&mut self, idx: usize, host: &str, path: Option<String>) {
        let server = self.server_named(host);
        self.connect_server(idx, server, path);
    }

    fn server_named(&self, host: &str) -> Server {
        self.servers()
            .into_iter()
            .find(|s| s.name == host)
            .unwrap_or_else(|| Server {
                name: host.to_string(),
                host: host.to_string(),
                port: None,
                start_path: None,
                theme: None,
                from_ssh_config: false,
            })
    }

    fn connect_server(&mut self, idx: usize, server: Server, path: Option<String>) {
        self.cancel_place();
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
        self.give_up_connect(idx);
        self.connect_cancel[idx] = Arc::default();
        let job = ConnectJob {
            idx,
            attempt: self.connect_gen,
            kind,
            target,
            socket: None,
            cancel: Arc::clone(&self.connect_cancel[idx]),
            unshared: None,
        };
        self.connecting[idx] = Some(job.attempt);
        self.connect_to[idx] = Some(job.target.clone());
        self.pending_master.retain(|j| j.idx != idx);
        self.note_connect(idx, job.attempt, &job.kind);
        self.status = Some(crate::tr!("연결 중… {}", "Connecting… {}", job.target.host));
        self.spawn_connect(job, false);
    }

    /// Tell the worker of the panel's last connect to stop waiting.
    fn give_up_connect(&self, idx: usize) {
        self.connect_cancel[idx].store(true, Ordering::Relaxed);
    }

    /// Run the non-interactive part of a connect on a worker. `authed`: the
    /// master was just started on the terminal, skip the liveness check.
    fn spawn_connect(&self, mut job: ConnectJob, authed: bool) {
        let cmd = Arc::clone(&self.cmd);
        let tx = self.connect_tx.clone();
        let batch = self.batch_login;
        std::thread::spawn(move || {
            let (idx, attempt) = (job.idx, job.attempt);
            if !authed {
                if remote::uses_master(&job.target)
                    && let Err(e) = session::ensure_control_dir(&job.target.control_path)
                {
                    let result = Err(crate::tr!("소켓 디렉터리: {e}", "Socket directory: {e}"));
                    let _ = tx.send(ConnectMsg::Done {
                        idx,
                        attempt,
                        result,
                        note: None,
                    });
                    return;
                }
                // what sits where hdir's socket is to be is not asked: it
                // may answer, and is no master of hdir's
                let blocked = blocked_socket(&*cmd, &mut job);
                // given up meanwhile (the answer is not looked at)
                if job.cancel.load(Ordering::Relaxed) {
                    let _ = tx.send(ConnectMsg::Done {
                        idx,
                        attempt,
                        result: Err(session::cancelled_msg().to_string()),
                        note: None,
                    });
                    return;
                }
                if let Some(why) = &blocked
                    && matches!(job.kind, ConnectKind::Reconnect(_))
                {
                    // said before any login
                    let result = job
                        .take_sharing(session::Sharing::Without(why.clone()))
                        .map(|()| ConnectDone::Revived);
                    let _ = tx.send(ConnectMsg::Done {
                        idx,
                        attempt,
                        result,
                        note: None,
                    });
                    return;
                }
                if blocked.is_some() || !session::master_alive(&*cmd, &job.target) {
                    if !batch {
                        if blocked.is_some() || !another_made_master(&*cmd, &mut job) {
                            let _ = tx.send(ConnectMsg::NeedAuth(job));
                            return;
                        }
                    } else if let Err(no) = session::start_master_without_a_terminal(
                        &*cmd,
                        &job.target,
                        job.socket.clone(),
                        &job.cancel,
                    )
                    .and_then(|sharing| Ok(job.take_sharing(sharing)?))
                    {
                        // it is answered in the box (`App::work_in_a_box`)
                        if no.asks && !job.cancel.load(Ordering::Relaxed) {
                            let _ = tx.send(ConnectMsg::NeedAuth(job));
                            return;
                        }
                        let result = Err(no.why);
                        let _ = tx.send(ConnectMsg::Done {
                            idx,
                            attempt,
                            result,
                            note: None,
                        });
                        return;
                    }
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
                if let Some(why) = &job.unshared {
                    crate::tr!(
                        "{e} · 연결 공유를 쓸 수 없어 키 인증(ssh-agent)이 필요함: {why}. 그 파일을 지우고 다시 연결하세요",
                        "{e} · key auth (ssh-agent) is required without connection sharing: {why}. To share again, remove that file and reconnect"
                    )
                } else if !job.target.control_path.as_os_str().is_empty() {
                    e
                } else {
                    crate::tr!(
                        "{e} · 이 OS의 ssh는 연결 유지를 지원하지 않아 키 인증(ssh-agent)이 필요함", "{e} · ssh on this OS cannot keep connections open, so key auth (ssh-agent) is required"
                    )
                }
            });
            let note = job.unshared.filter(|_| result.is_ok());
            let _ = tx.send(ConnectMsg::Done {
                idx,
                attempt,
                result,
                note,
            });
        });
    }

    /// Is a connect in flight (including one waiting for the terminal)?
    pub fn is_connecting(&self) -> bool {
        self.connecting.iter().any(Option::is_some)
    }

    /// A login waits for the terminal. It gets it only when no window is
    /// open: what is being typed there must not become a password.
    pub fn has_pending_master(&self) -> bool {
        !self.pending_master.is_empty() && self.terminal_free() && self.windows_in_the_way() == 0
    }

    /// The login, editor or program that waits for the windows to close,
    /// and how the note says it.
    fn what_waits(&self) -> Option<(Ticket, String)> {
        let clean = |name: &OsStr| crate::search_view::clean(&name.to_string_lossy());
        if let Some(job) = self.pending_master.front()
            && self.connecting[job.idx] == Some(job.attempt)
        {
            let name = crate::search_view::clean(job.name());
            return Some((
                Ticket::Login(job.attempt),
                crate::tr!(
                    "{name} 연결이 비밀번호 입력을 기다림",
                    "{name} waits for a password"
                ),
            ));
        }
        if let Some(ask) = &self.waiting_ask {
            let name = clean(ask.remote.file_name().unwrap_or_default());
            return Some((
                Ticket::Ask(ask.ticket),
                crate::tr!(
                    "{name} sudoedit 확인이 기다림",
                    "The sudoedit question for {name} waits"
                ),
            ));
        }
        if let Some(w) = &self.waiting_edit
            && !self.clear_for(w)
        {
            let name = clean(&w.job.name);
            return Some((
                Ticket::Edit(w.ticket),
                crate::tr!("{name} 편집기가 기다림", "The editor for {name} waits"),
            ));
        }
        let (ticket, job) = self.waiting_run.as_ref()?;
        let name = clean(&job.name);
        Some((
            Ticket::Run(*ticket),
            crate::tr!("{name} 실행이 기다림", "{name} waits to be run"),
        ))
    }

    /// Say that something waits for the windows to close: once, and again
    /// when the windows in the way are other ones.
    fn note_waiting(&mut self) -> bool {
        let windows = self.windows_in_the_way();
        if windows == 0 {
            return false;
        }
        let Some((ticket, what)) = self.what_waits() else {
            return false;
        };
        if self.waiting_said == Some((ticket, windows)) {
            return false;
        }
        self.waiting_said = Some((ticket, windows));
        let what = match &self.waiting_instead {
            Some((t, gone)) if *t == ticket => format!("{gone} · {what}"),
            _ => what,
        };
        let close = match view_name(windows) {
            Some(view) => crate::tr!(
                "{view} 화면을 닫으면 계속",
                "close the {view} view to go on"
            ),
            None if windows == SHELL_BIT => crate::i18n::t(
                "셸에서 파일로 나가면 계속: \\ Tab",
                "goes on when you leave the shell: \\ Tab",
            )
            .to_string(),
            None if windows & !TYPING_BITS == 0 => crate::i18n::t(
                "검색·필터 입력을 끝내면 계속: Enter·Esc",
                "goes on when the search or filter input ends: Enter or Esc",
            )
            .to_string(),
            None => crate::i18n::t("창을 닫으면 계속", "close the window to go on").to_string(),
        };
        self.status = Some(format!("{what} ({close})"));
        true
    }

    /// Run the queued `ssh -fN` on the real terminal (password / host key
    /// prompts): `suspend` leaves the TUI, runs the closure, and re-enters.
    pub fn run_master(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.master_work();
        self.run_here(work, suspend);
    }

    fn master_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let job = loop {
            let job = self.pending_master.pop_front()?;
            if self.connecting[job.idx] == Some(job.attempt) {
                break job;
            } // else superseded
        };
        let title = crate::tr!("연결: {}", "Connect: {}", job.name());
        let work = Work::new(
            job,
            |job, hands| {
                hands.discard();
                // (see `ConnectJob::take_sharing`)
                let alone = matches!(job.kind, ConnectKind::New { .. });
                session::start_master_at(
                    &*hands.cmd,
                    &job.target,
                    job.socket.clone(),
                    alone,
                    &mut hands.out(),
                )
                .and_then(|sharing| job.take_sharing(sharing))
            },
            |app, job, came, left| app.logged_in(job, left.map(|()| or_not_run(came))),
        );
        Some(work.titled(title))
    }

    /// The login on the terminal is done.
    fn logged_in(&mut self, job: ConnectJob, outcome: std::io::Result<EditResult>) {
        if self.connecting[job.idx] != Some(job.attempt) {
            return; // superseded
        }
        match outcome {
            Err(e) => {
                self.connecting[job.idx] = None;
                self.status = Some(crate::tr!(
                    "터미널 복귀 실패: {e}",
                    "Terminal restore failed: {e}"
                ));
            }
            Ok(Ok(())) => {
                self.status = Some(crate::tr!("연결 중… {}", "Connecting… {}", job.target.host));
                self.spawn_connect(job, true);
            }
            Ok(Err(e)) => {
                self.connecting[job.idx] = None;
                self.tell_connect_failure(job.idx, &e);
                let e = session::in_one_line(&e);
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
                    note,
                } => {
                    if self.connecting[idx] != Some(attempt) {
                        continue;
                    }
                    self.connecting[idx] = None;
                    changed = true;
                    match result {
                        Ok(ConnectDone::Established(e)) => self.connected(idx, attempt, e),
                        Ok(ConnectDone::Revived) => {
                            self.status = Some(crate::i18n::t("재연결됨", "Reconnected").into());
                            self.reload_remote_panels();
                        }
                        Err(e) => {
                            self.tell_connect_failure(idx, &e);
                            let e = session::in_one_line(&e);
                            self.status =
                                Some(crate::tr!("연결 실패: {e}", "Connection failed: {e}"))
                        }
                    }
                    if let Some(why) = note {
                        let why = crate::search_view::clean(&why);
                        let so_far = self.status.take().unwrap_or_default();
                        self.status = Some(crate::tr!(
                            "{so_far} · 연결 공유 안 함: {why}",
                            "{so_far} · not shared: {why}"
                        ));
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

    /// Reload every panel showing a remote location (after a reconnect). A
    /// panel on its way somewhere is asked for that move again instead: a
    /// reload of the folder still shown would take its place.
    fn reload_remote_panels(&mut self) {
        for i in 0..2 {
            if !self.panels[i].location.is_remote() {
                continue;
            }
            // (the pending load is the latest one: an older move is gone)
            let moving = self.panels[i]
                .loading
                .as_ref()
                .filter(|r| r.kind != LoadKind::Reload)
                .map(|r| r.id);
            match moving {
                Some(old) => self.ask_again(i, old),
                None => self.reload_panel(i, None),
            }
        }
    }

    /// Ask for the pending move `old` of panel `idx` once more, under a new id
    /// that whatever waits for that load now follows.
    fn ask_again(&mut self, idx: usize, old: u64) {
        let id = self.next_id();
        let Some(req) = self.panels[idx].begin_again(id) else {
            return;
        };
        if let Some((_, load)) = self.window_jump.as_mut().filter(|(_, l)| *l == old) {
            *load = id;
        }
        if self.goto_hidden[idx] == Some(old) {
            self.goto_hidden[idx] = Some(id);
        }
        if let Some((load, _)) = self.leaving[idx].as_mut().filter(|(l, _)| *l == old) {
            *load = id;
        }
        self.cd_load_asked_again(idx, old, id);
        self.asked_again[idx] = Some(id);
        // not `dispatch`: the user did not move the panel again, so a
        // connection asked for since may still take it
        self.send_load(idx, req);
    }

    /// `:local` / picking "로컬": back to the last local directory.
    /// Show the local folder `dir` in panel `idx` (leaving a server if it
    /// showed one): a drive picked in the location menu.
    fn go_local_dir(&mut self, idx: usize, dir: PathBuf) {
        self.go_local_dir_focus(idx, dir, None);
    }

    /// Go to a file a search found: its folder, the cursor on it (and a
    /// note when the listing does not have it).
    fn go_to_found(&mut self, path: &Path) {
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            let idx = self.active;
            self.go_local_dir_focus(idx, dir.to_path_buf(), Some(name.to_os_string()));
            self.report_missing = Some(idx);
        }
    }

    /// [`go_local_dir`](Self::go_local_dir) with the cursor on `focus`.
    fn go_local_dir_focus(&mut self, idx: usize, dir: PathBuf, focus: Option<OsString>) {
        self.report_missing = None;
        self.give_up_connect(idx);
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
        self.cancel_place();
        self.drop_cd(idx);
        self.give_up_connect(idx);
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
        // (opened with options: the theme is that of the server's own name)
        let own = |c: &servers::ServerConfig| c.name.as_ref() == Some(&sess.name);
        let name = match cmdline::parse_ssh_line(&sess.name) {
            Ok(line) if !self.settings.config.servers.iter().any(own) => line.server,
            _ => sess.name.clone(),
        };
        let server = Server {
            name,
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

    /// The queued one is the shell itself (HDIR-349), not a command line.
    pub fn has_pending_subshell(&self) -> bool {
        self.has_pending_shell() && self.pending_shell.as_ref().is_some_and(|j| j.cmd.is_none())
    }

    pub fn has_pending_shell(&self) -> bool {
        self.pending_shell.is_some() && self.terminal_free()
    }

    /// Run the queued command line command: `suspend` leaves the TUI, calls
    /// the closure (shell, then the exit code and a key prompt) and re-enters;
    /// then both panels reload and the exit code goes to the status line.
    pub fn run_shell(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.shell_work();
        self.run_here(work, suspend);
    }

    fn shell_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let job = self.pending_shell.take()?;
        let Some(cmd) = job.cmd else {
            return Some(self.subshell_work(job.cwd, job.session));
        };
        // A remote command runs through the local `ssh`; the local process
        // has no meaningful cwd of its own.
        let (argv, run_cwd) = match &job.session {
            Some(s) => (
                remote::remote_shell_argv(
                    &s.target,
                    &crate::platform::remote_bytes(job.cwd.as_os_str()),
                    &cmd,
                ),
                PathBuf::from("."),
            ),
            None => (cmdline::shell_argv(&self.shell_path, &cmd), job.cwd.clone()),
        };
        let title = cmd.clone();
        let work = Work::new(
            cmd,
            move |_, hands| {
                let r = hands.launcher.run_shell(&argv, &run_cwd);
                if let Ok(code) = &r {
                    hands.launcher.wait_key_after(*code);
                }
                r
            },
            |app, cmd, came, left| app.command_ran(&cmd, or_not_run(came), left),
        );
        Some(work.titled(title))
    }

    fn command_ran(
        &mut self,
        cmd: &str,
        result: Result<i32, String>,
        outcome: std::io::Result<()>,
    ) {
        self.reload_git();
        self.reload_both();
        if let Err(e) = &result
            && outcome.is_ok()
        {
            self.tell_not_started(cmd, e);
        }
        self.status = Some(match (outcome, result) {
            (Err(e), _) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
            (Ok(_), Ok(code)) => {
                crate::tr!("종료 코드 {code}: {}", "Exit code {code}: {}", cmd)
            }
            (Ok(_), Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", cmd),
        });
    }

    /// The second half of [`open_subshell`](Self::open_subshell), with the
    /// TUI down: no key prompt after it, and what the shell ends with is that
    /// of its last command, so it is not told.
    fn subshell_work(&mut self, cwd: PathBuf, session: Option<Arc<RemoteSession>>) -> Work {
        let os = launcher::TargetOs::current();
        let (argv, run_cwd) = match &session {
            Some(s) => (
                remote::remote_login_shell_argv(
                    &s.target,
                    &crate::platform::remote_bytes(cwd.as_os_str()),
                ),
                PathBuf::from("."),
            ),
            None => (
                crate::subshell::local_argv(&self.shell_path, os),
                cwd.clone(),
            ),
        };
        let mut env = vec![(OsString::from(crate::subshell::ENV), OsString::from("1"))];
        // a folder reached through a link keeps its spelling in the shell
        if cfg!(unix) && session.is_none() {
            env.push(("PWD".into(), cwd.clone().into_os_string()));
        }
        let fallback = match &session {
            Some(_) => None,
            None => crate::subshell::fallback_argv(&self.shell_path, os),
        };
        let kind = match &session {
            // the server's shell is taken for a POSIX one
            Some(_) => cmdline::ShellKind::Posix,
            None => cmdline::shell_kind(&self.shell_path),
        };
        // (what is queued does not wait for the window's box, as this would say)
        let jobs = !self.batch_login && !self.blockers().is_empty();
        let banner = crate::subshell::banner(kind, jobs);
        let title = match &session {
            Some(s) => crate::tr!("셸: {}", "Shell: {}", s.target.host),
            None => String::new(),
        };
        let local = session.is_none();
        let program = argv[0].to_string_lossy().into_owned();
        let work = Work::new(
            (cwd, session),
            move |_, hands| {
                let launcher = &hands.launcher;
                launcher.say(&banner);
                // typed ahead at hdir: no command for the shell
                hands.discard();
                let mut r = crate::term::keeping_the_terminal(|| {
                    launcher.run_subshell(&argv, &run_cwd, &env)
                });
                if r.is_err()
                    && let Some(argv) = &fallback
                {
                    r = crate::term::keeping_the_terminal(|| {
                        launcher.run_subshell(argv, &run_cwd, &env)
                    });
                }
                // typed or pasted beyond `exit`: no keys for hdir
                hands.discard();
                // asked here, with the screen down: a drive that does not
                // answer has held up the start already
                let gone = r.is_err() && local && !run_cwd.is_dir();
                (r, gone)
            },
            move |app, (cwd, session), came, left| {
                let (result, gone) = came.unzip();
                let ran = (or_not_run(result), gone.unwrap_or(false));
                app.subshell_ended(&program, &cwd, session, ran, left);
            },
        );
        work.titled(title)
    }

    /// The shell is done; `gone`: its folder is no longer there.
    fn subshell_ended(
        &mut self,
        program: &str,
        cwd: &Path,
        session: Option<Arc<RemoteSession>>,
        (result, gone): (Result<i32, String>, bool),
        outcome: std::io::Result<()>,
    ) {
        self.reload_git();
        self.reload_both();
        if let Err(e) = &result
            && outcome.is_ok()
            && !gone
        {
            self.tell_not_started(program, e);
        }
        self.status = match (outcome, result, session) {
            (Err(e), ..) => Some(crate::tr!(
                "터미널 복귀 실패: {e}",
                "Terminal restore failed: {e}"
            )),
            (_, Err(_), _) if gone => {
                let dir = crate::compare_view::sanitize(&cwd.to_string_lossy());
                Some(crate::tr!(
                    "폴더가 없음: {dir}",
                    "The folder is gone: {dir}"
                ))
            }
            (_, Err(e), _) => Some(crate::tr!("오류: {program}: {e}", "Error: {program}: {e}")),
            // ssh's own failure, or the shell's last command: the master
            // tells them apart
            (_, Ok(255), Some(s)) if remote::uses_master(&s.target) && !s.revive() => {
                Some(disconnected_msg().into())
            }
            _ => None,
        };
    }

    /// The user's own shell in the active panel's folder (HDIR-349). A job's
    /// question that waits is shown first; a front end without a terminal
    /// opens a new one instead.
    fn open_subshell(&mut self) {
        if self.trash_views[self.active].is_some() {
            self.say_no_shell_in_trash();
            return;
        }
        if (self.pending_conflict.is_some() || self.pending_large.is_some())
            && let Some(id) = self.job.as_ref().map(|j| j.id)
        {
            self.ask_put_aside = false;
            self.ask_wanted = Some(id);
            self.open_pending_conflict();
            return;
        }
        let panel = self.active_panel();
        let remote = panel.location.session().cloned();
        if self.batch_login && remote.is_none() {
            self.open_in_terminal();
            return;
        }
        if panel.location.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "검색 결과 목록에서는 셸을 열 수 없음",
                    "Cannot open a shell on a search result list",
                )
                .into(),
            );
            return;
        }
        let cwd = panel.cwd.clone();
        match &remote {
            Some(s) if !s.is_alive() => {
                self.status = Some(disconnected_msg().into());
                return;
            }
            Some(_) => {}
            None => {
                if let Err(why) = crate::platform::plain_only(&cwd) {
                    self.status = Some(why);
                    return;
                }
            }
        }
        self.pending_shell = Some(ShellJob {
            cmd: None,
            cwd,
            session: remote,
        });
    }

    /// The trash view shows no folder a shell could be in.
    fn say_no_shell_in_trash(&mut self) {
        self.status = Some(
            crate::i18n::t(
                "휴지통에서는 셸을 열 수 없음",
                "Cannot open a shell in the trash",
            )
            .into(),
        );
    }

    /// hdir was started inside a shell that hdir opened (`value` of
    /// [`crate::subshell::ENV`]): said once, in the status line.
    pub fn note_subshell(&mut self, value: Option<OsString>) {
        if value.is_none_or(|v| v.is_empty()) {
            return;
        }
        let notice = crate::subshell::nested_notice();
        self.status = Some(match self.status.take() {
            Some(said) => format!("{said} · {notice}"),
            None => notice.to_string(),
        });
    }

    #[cfg(test)]
    fn pending_monitor_is_none(&self) -> bool {
        self.pending_monitor.is_none()
    }

    pub fn has_pending_monitor(&self) -> bool {
        (self.pending_monitor.is_some() || self.signs_waiting()) && self.terminal_free()
    }

    /// The next one of those is a commit that is signed: it comes from a
    /// worker, and what was typed since is no password.
    pub fn signs_in_terminal(&self) -> bool {
        self.signs_waiting()
    }

    /// The system monitor key: queue btop (or htop, top) for the active
    /// panel. A server panel gets the server's own, over `ssh -t` on the
    /// master; on Windows without btop the built-in pane opens instead.
    fn open_system_monitor(&mut self) {
        if self.trash_views[self.active].is_some() {
            self.status = Some(
                crate::i18n::t(
                    "휴지통에서는 시스템 모니터를 열 수 없음",
                    "Cannot open the system monitor in the trash",
                )
                .into(),
            );
            return;
        }
        let cfg = &self.settings.monitor;
        if let Some(session) = self.active_panel().location.session().cloned() {
            if !session.is_alive() {
                self.status = Some(disconnected_msg().into());
                return;
            }
            let cwd = self.active_panel().cwd.clone();
            let argv = remote::remote_tty_argv(
                &session.target,
                &crate::platform::remote_bytes(cwd.as_os_str()),
                &crate::sysmon::remote_script(&cfg.remote_command),
            );
            self.pending_monitor = Some(MonitorJob {
                argv,
                cwd: PathBuf::from("."),
                label: session.target.host.clone(),
                done: None,
                ..Default::default()
            });
            return;
        }
        let have = Arc::clone(&self.monitor_env.have);
        match crate::sysmon::local_plan(&cfg.command, self.monitor_env.windows, &*have) {
            crate::sysmon::LocalPlan::Run(argv) => {
                self.pending_monitor = Some(MonitorJob {
                    label: argv[0].clone(),
                    argv: argv.into_iter().map(OsString::from).collect(),
                    cwd: self.active_panel().real_cwd(),
                    done: None,
                    ..Default::default()
                });
            }
            crate::sysmon::LocalPlan::BuiltinMonitor(name) => {
                // (beside the files: it gets the keys)
                if self.monitor.is_none() || self.tool_window().is_none() {
                    self.toggle_monitor();
                }
                let hint = if name == "btop" {
                    crate::i18n::t(
                        " (btop4win을 설치하면 btop을 실행)",
                        " (install btop4win to run btop)",
                    )
                } else {
                    ""
                };
                self.status = Some(crate::tr!(
                    "{name}이(가) 없어 내장 모니터를 엽니다{hint}",
                    "{name} not found: opened the built-in monitor{hint}"
                ));
            }
            crate::sysmon::LocalPlan::Unavailable(why) => self.status = Some(why),
        }
    }

    /// Run the queued system monitor: `suspend` leaves the TUI, calls the
    /// closure (the program, which has the terminal until it quits) and
    /// re-enters. There is no key prompt after it (a monitor ends with its
    /// own quit key) and the panels are not reloaded (the folder watcher
    /// does that, if a person killed something that wrote files).
    pub fn run_monitor(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.monitor_work();
        self.run_here(work, suspend);
    }

    fn monitor_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        if let Some((order, top)) = self.git_write.sign.take() {
            return self.signed_work(order, top);
        }
        let job = self.pending_monitor.take()?;
        let title = job.label.clone();
        let work = Work::new(
            job,
            |job, hands| {
                let launcher = &hands.launcher;
                let r = launcher.run_shell_env(&job.argv, &job.cwd, &job.env);
                // what ssh or the program said on the terminal goes away with
                // the alternate screen: let it be read first
                match &r {
                    Ok(0) => {}
                    Ok(code) => launcher.wait_key_after(*code),
                    Err(_) => launcher.wait_key(),
                }
                r
            },
            |app, job, came, left| app.monitor_ended(&job, or_not_run(came), left),
        );
        Some(work.titled(title))
    }

    fn monitor_ended(
        &mut self,
        job: &MonitorJob,
        result: Result<i32, String>,
        outcome: std::io::Result<()>,
    ) {
        if job.reload {
            self.reload_both();
        }
        if outcome.is_ok() {
            match &result {
                Err(e) => self.tell_item_not_started(&job.label, e),
                // (130 and no code at all: the user broke it off)
                Ok(code) if job.action && *code > 0 && *code != 130 => {
                    let why = crate::tr!("종료 코드 {code}", "Exit code {code}");
                    self.tell_item_failure(
                        crate::i18n::t("서비스 작업 실패", "Service action failed"),
                        &job.label,
                        &why,
                    );
                }
                // the monitor itself was not there
                Ok(code) if job.done.is_none() && launcher::shell_could_not_start(*code) => {
                    let why = crate::tr!("종료 코드 {code}", "Exit code {code}");
                    self.tell_item_not_started(&job.label, &why);
                }
                Ok(_) => {}
            }
        }
        self.status = Some(match (outcome, result) {
            (Err(e), _) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
            (Ok(_), Ok(0)) => job.done.clone().unwrap_or_else(|| {
                crate::tr!(
                    "시스템 모니터 종료: {}",
                    "System monitor closed: {}",
                    job.label
                )
            }),
            (Ok(_), Ok(code)) => {
                crate::tr!("종료 코드 {code}: {}", "Exit code {code}: {}", job.label)
            }
            (Ok(_), Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", job.label),
        });
    }

    /// Run a panel-context action.
    fn panel_action(&mut self, action: Action) {
        // another window takes its place
        use Action as A;
        if matches!(
            action,
            A::Git
                | A::Cron
                | A::Docker
                | A::Services
                | A::Packages
                | A::Monitor
                | A::DiskUsage
                | A::FollowLog
        ) {
            self.faillog = None;
        }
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
        if let Some(block) = crate::feed::list_block(
            action,
            self.active_panel().is_list(),
            self.other_panel().is_list(),
        ) {
            self.status = Some(match block {
                crate::feed::ListBlock::NotAFolder => crate::i18n::t(
                    "찾기 목록은 폴더가 아님: 여기에 만들거나 복사해 넣을 수 없음",
                    "A found-files list is not a folder: nothing can be made or put in it",
                )
                .into(),
                crate::feed::ListBlock::Unsupported => crate::i18n::t(
                    "찾기 목록에서는 지원하지 않음",
                    "Not supported on a found-files list",
                )
                .into(),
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
                // a cleanup's move is cancelled in its window or the list only
                if self.cleanup_delete.is_some() {
                    self.say_esc_spares();
                } else if let Some(id) = self
                    .job
                    .as_ref()
                    .map(|j| j.id)
                    .filter(|&id| self.panel_esc_spares(id))
                {
                    if self.waits_for_answer(id) {
                        // the line goes back to saying how to answer
                        self.status = None;
                    } else {
                        self.say_esc_spares();
                    }
                } else if let Some(job) = self.job.as_mut() {
                    job.handle.cancel();
                    job.cancelling = true;
                    let mut told = crate::i18n::t("취소 중…", "Cancelling…").to_string();
                    if self.beside().iter().any(|b| !b.cancelling) {
                        let keys = self.jobs_keys();
                        told.push_str(&crate::tr!(
                            " 다른 작업은 작업 목록({keys})에서 취소",
                            " Cancel the other jobs in the job list ({keys})"
                        ));
                    }
                    self.status = Some(told);
                } else if let Some(id) = self.beside().first().map(|b| b.id) {
                    if self.panel_esc_spares(id) {
                        self.say_esc_spares();
                    } else {
                        self.cancel_beside(id);
                    }
                } else if self.active_panel().is_list() {
                    // no job to stop: Esc leaves the list, as Backspace does
                    self.panel_action(Action::Parent);
                }
            }
            Action::JobList => {
                if !self.show_hidden_job_window() {
                    self.open_job_list();
                }
            }
            Action::GoHome => self.go_home(),
            Action::GoToPath => self.open_go_to_path(),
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
            Action::NewFile => self.open_new_file(),
            Action::Rename => self.open_rename(),
            Action::TrashView => self.open_trash_view(),
            // the trash view has it (F7 there)
            Action::EmptyTrash => {
                self.status = Some(
                    crate::i18n::t(
                        "휴지통 보기(Alt+F8)에서 비울 수 있음",
                        "Empty it from the trash view (Alt+F8)",
                    )
                    .into(),
                );
            }
            Action::SelectOlder => {
                self.status = Some(
                    crate::i18n::t(
                        "휴지통 보기(Alt+F8)에서 쓸 수 있음",
                        "Available in the trash view (Alt+F8)",
                    )
                    .into(),
                );
            }
            Action::Delete => self.open_trash(),
            // A remote panel has no trash, so F8 already deletes for good there.
            Action::DeletePermanent if remote_here => self.open_trash(),
            Action::DeletePermanent => self.open_delete_permanent(),
            Action::Quit | Action::QuitNoCd => {
                self.quit_or_ask(action == Action::Quit, Context::Panel)
            }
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
            Action::ConnectLeft => self.connect_side(0),
            Action::ConnectRight => self.connect_side(1),
            Action::Locations => self.open_location_menu(self.active),
            Action::OpenWith => self.open_with_menu(),
            Action::Menu => self.open_main_menu(),
            Action::Help => self.open_help(),
            Action::Favorites => {
                self.open_favorites(0);
                self.check_favorites();
            }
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
            Action::FileJump => self.open_file_jump(),
            Action::ShowFolder => self.show_entry_folder(),
            Action::CommandPalette => self.open_command_palette(),
            Action::Aliases => self.open_aliases(),
            Action::DirJump => self.open_dir_jump(),
            Action::Sort => self.open_sort(),
            Action::Filter => self.open_filter(),
            Action::MultiRename => self.open_multi_rename(),
            Action::CompareFiles => self.open_compare(),
            Action::CompareDirs => self.open_dircmp(),
            Action::QuickView => self.toggle_quick_view(),
            Action::ThirdColumn => self.toggle_third_column(),
            Action::PanelCount => self.toggle_panel_count(),
            Action::FollowLog => self.toggle_follow(),
            Action::DiskUsage => self.toggle_du(),
            Action::Monitor => self.toggle_monitor(),
            Action::SystemMonitor => self.open_system_monitor(),
            Action::Docker => self.toggle_docker(),
            Action::Services => self.toggle_services(),
            Action::Packages => self.toggle_packages(),
            Action::Cron => self.toggle_cron(),
            Action::FailureLog => self.toggle_faillog(),
            Action::Git => self.toggle_git(),
            Action::CleanDownloads => self.open_cleanup_downloads(),
            Action::CleanFolder => self.open_cleanup_folder(),
            Action::Update => self.open_update(),
            Action::CycleColumns => self.cycle_columns(),
            Action::CopyPath => self.copy_path(),
            Action::Pack => self.open_pack(),
            Action::ToggleExec => self.run_toggle_exec(),
            Action::Chmod => self.open_chmod(),
            Action::Chown => self.open_chown(),
            Action::MakeSymlink => self.open_make_symlink(),
            Action::Checksum => self.start_checksum_single(),
            Action::CompareChecksum => self.start_checksum_compare(),
            Action::OpenIde => self.open_in_ide(),
            Action::OpenTerminal => self.open_in_terminal(),
            Action::Subshell => self.open_subshell(),
            Action::PanelShell => self.toggle_shell(),
            Action::CopyPathMenu => self.open_copy_path_menu(),
            Action::SelectPattern => self.open_select_pattern(true),
            Action::UnselectPattern => self.open_select_pattern(false),
            Action::SelectSameExt => self.select_same_extension(true),
            Action::UnselectSameExt => self.select_same_extension(false),
            Action::InvertSelect => {
                self.active_panel_mut().invert_selection();
                self.selection_status();
            }
            Action::SelectAll => {
                self.active_panel_mut().select_all();
                self.selection_status();
            }
            Action::Confirm
            | Action::Cancel
            | Action::FollowPause
            | Action::FollowFilter
            | Action::FollowFull
            | Action::ScrollLeft
            | Action::ScrollRight
            | Action::Expand
            | Action::Collapse
            | Action::ExpandAll
            | Action::CollapseAll
            | Action::ToggleMarkdown
            | Action::ToggleJson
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
            | Action::SearchNext
            | Action::FeedPanel
            | Action::SearchRegex
            | Action::SearchCase => {}
        }
    }

    /// Alt+O on a list of found files: go to the folder of the entry under
    /// the cursor, the cursor on it.
    fn show_entry_folder(&mut self) {
        let panel = self.active_panel();
        if !panel.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "찾기 목록에서만 쓸 수 있음",
                    "Only for a list of found files",
                )
                .into(),
            );
            return;
        }
        let Some(e) = panel.current() else {
            return;
        };
        let path = panel.entry_path(e);
        self.go_to_found(&path);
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
        let path = panel.entry_path(e);
        match panel.location.session().cloned() {
            Some(session) => self.start_remote_access(session, path),
            None => self.edit_or_sudoedit(path),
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
        let for_edit = matches!(purpose, FetchPurpose::Edit | FetchPurpose::ViewerEdit);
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
        from_viewer: bool,
    ) {
        let Some(name) = remote.file_name().map(OsString::from) else {
            return;
        };
        let (visual, editor) = &self.editor_vars;
        match editor::editor_argv(visual.as_deref(), editor.as_deref(), &copy.local) {
            Ok(argv) => {
                self.status = None;
                let ticket = self.next_id();
                // the newest one wins: a copy it replaces was never edited
                if let Some(old) = self.waiting_edit.take()
                    && old.ctx.remote != remote
                {
                    let gone = crate::search_view::clean(&old.job.name.to_string_lossy());
                    let gone = crate::tr!("{gone} 편집 취소", "Edit of {gone} dropped");
                    self.status = Some(gone.clone());
                    self.waiting_instead = Some((Ticket::Edit(ticket), gone));
                }
                self.waiting_edit = Some(WaitingEdit {
                    ticket,
                    from_viewer,
                    job: EditJob {
                        argv,
                        panel,
                        name,
                        listed: true,
                    },
                    ctx: RemoteEditCtx {
                        session,
                        remote,
                        copy,
                    },
                });
            }
            Err(e) => self.status = Some(e),
        }
    }

    /// Queue an edit of `path` (a file in the active panel's directory).
    fn queue_edit(&mut self, path: &std::path::Path) {
        self.queue_edit_at(path, None);
    }

    /// [`queue_edit`](Self::queue_edit) with the editor told the line, when
    /// it is one that takes it.
    fn queue_edit_at(&mut self, path: &std::path::Path, line: Option<usize>) {
        if let Err(why) = crate::platform::plain_only(path) {
            self.status = Some(why);
            return;
        }
        // the cursor goes back to the entry by its key: in a list that is
        // the path below the searched folder, not the bare name
        let key = self.active_panel().key_of(path);
        let listed = key.is_some();
        let Some(name) = key.or_else(|| path.file_name().map(OsString::from)) else {
            return;
        };
        self.server_ui.editing = false;
        let (visual, editor) = &self.editor_vars;
        match editor::editor_argv_at(visual.as_deref(), editor.as_deref(), path, line) {
            Ok(argv) => {
                self.status = (line.is_some() && !editor::takes_line(&argv[0].to_string_lossy()))
                    .then(|| {
                        crate::i18n::t(
                            "이 편집기는 줄 이동을 받지 않아 파일만 엶",
                            "This editor takes no line: the file only",
                        )
                        .to_string()
                    });
                self.pending_edit = Some(EditJob {
                    argv,
                    panel: self.active,
                    name,
                    listed,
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

    /// Only the active panel is on screen (narrow window, or the menu).
    fn one_panel(&self) -> bool {
        is_single(
            self.term_width,
            self.settings.ui.single_panel_width,
            self.panel_count,
        )
    }

    /// No room for a pane beside the panel: it takes the whole screen.
    fn no_side(&self) -> bool {
        self.one_panel() || self.term_width < ui::QUICK_VIEW_MIN_WIDTH
    }

    /// The view that stands in the other panel's place, if one is open.
    fn other_view(&self) -> Option<OtherView> {
        if self.follow.is_some() {
            Some(OtherView::Follow)
        } else if self.monitor_beside() {
            Some(OtherView::Monitor)
        } else if self.shell_shown() && (self.shell_full() || !self.no_side()) {
            Some(OtherView::Shell)
        } else {
            self.quick_live().then_some(OtherView::QuickView)
        }
    }

    /// The other panel is not on screen: one panel is shown, or a view (a
    /// trash list too) stands in its place. Decided as the drawing decides.
    fn other_panel_hidden(&self) -> bool {
        // the folder behind a trash list is out of sight as well
        if self.trash_views[1 - self.active.min(1)].is_some() {
            return true;
        }
        let shown = compute(&Input {
            term_width: self.term_width,
            threshold: self.settings.ui.single_panel_width,
            user: self.panel_count,
            screen: self.mode,
            body: ratatui::layout::Rect::new(0, 0, self.term_width, 1),
            active: self.active,
            view: self.other_view(),
            // the line has been sent: it is closed
            input_open: false,
        });
        shown.panels[1 - self.active.min(1)].is_none()
    }

    /// `\ v p`: the other number of panels than is on screen.
    fn toggle_panel_count(&mut self) {
        self.panel_count = self
            .panel_count
            .toggled(self.term_width, self.settings.ui.single_panel_width);
        self.status = Some(if self.one_panel() {
            crate::i18n::t("패널 한 개", "One panel").into()
        } else {
            crate::i18n::t("패널 두 개", "Two panels").into()
        });
    }

    /// Quick View is on and the window is wide enough to show it.
    fn quick_live(&self) -> bool {
        self.quick_view
            && self.mode == Mode::Classic
            && self.term_width >= ui::QUICK_VIEW_MIN_WIDTH
            && self.follow.is_none()
            && !self.monitor_beside()
            && !self.shell_shown()
    }

    /// A preview is on screen (Dev's area or Quick View's half), so it is
    /// worth computing. Otherwise nothing is read.
    fn preview_enabled(&self) -> bool {
        !self.tool_full()
            && (self.mode == Mode::Dev || self.quick_live() || self.third_preview_wanted())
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
        if let Some(jump) = &self.jump
            && self.quick_live()
        {
            // the popup covers the panels: the preview follows its cursor
            return jump.current().map(|hit| PreviewTarget {
                path: jump.path_of(hit),
                session: None,
                archive: None,
            });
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
            path: panel.entry_path(e),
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
        let visible = target.is_some();
        let st = &mut self.preview;
        if target != st.wanted {
            st.wanted = target;
            st.wanted_at = Instant::now();
            st.requested = false;
            st.wanted_worker = None;
            st.latest_id += 1; // anything in flight is now stale
            st.cancel_in_flight();
            st.preloader.reset();
            if st.wanted.is_none() {
                st.shown = None;
            }
        }
        let mut changed = false;
        while let Ok((id, path, result, key, read)) = st.rx.try_recv() {
            let reader = match read {
                PreviewRead::Ahead(r) => {
                    st.preloader.finish(r);
                    None
                }
                PreviewRead::Shown(w) => {
                    st.workers.finish(w);
                    Some(w)
                }
            };
            let current = reader.filter(|_| id == st.latest_id);
            if current.is_some_and(|w| w <= st.answered) {
                continue; // a read that was given up, and a newer one has answered
            }
            if let Some(k) = key {
                if matches!(result, Preview::Error(_)) {
                    if current.is_some() {
                        st.cache.remove(&k); // an older answer: no longer so
                    }
                } else if current.is_some() || !st.cache.contains(&k) {
                    // (a read for an earlier position may be the older one)
                    st.cache.put(k, result.clone());
                }
            }
            if let Some(w) = current {
                // (also when the read had been given up: here is its answer.
                // The read that took its place is not waited for, unless
                // the answer is an error: that one may do better)
                if st.wanted.as_ref() == Some(&path) {
                    st.requested = true;
                    st.answered = w;
                    if st.wanted_worker == Some(w) || !matches!(result, Preview::Error(_)) {
                        st.wanted_worker = None;
                    }
                }
                st.shown = Some((path, result));
                changed = true;
            }
        }
        let now = self.preview.now();
        let gave_up = self.preview.workers.expire(now);
        if let Some(w) = self.preview.wanted_worker
            && gave_up.contains(&w)
        {
            // the read for this position is stuck: ask again on a free slot
            self.preview.wanted_worker = None;
            self.preview.requested = false;
        }
        if let Some(target) = self.preview.wanted.clone()
            && self.viewer.is_none()
            && !self.preview.requested
        {
            let key = self.preview_key(&target);
            let hook = hook_for(&self.settings.preview, &target).cloned();
            let st = &mut self.preview;
            // remote and archive reads carry their own timeouts; a hook has
            // its own, and the worker is not given up before it ends
            let limit = if target.session.is_some() || target.archive.is_some() {
                preview_sched::REMOTE_STUCK_AFTER
            } else if let Some(h) = &hook {
                st.stuck_after.max(h.timeout() + Duration::from_secs(1))
            } else {
                st.stuck_after
            };
            if let Some(hit) = key.as_ref().and_then(|k| st.cache.get(k)) {
                st.shown = Some((target, hit));
                st.requested = true;
                changed = true;
            } else if st.wanted_at.elapsed() >= self.preview_debounce
                && let Some(w) = st.workers.try_start(now, limit)
            {
                st.requested = true;
                st.wanted_worker = Some(w);
                let (id, tx) = (st.latest_id, st.tx.clone());
                let runner = Arc::clone(&self.preview_runner);
                let away = Arc::clone(&self.away);
                let cancel = Arc::clone(&st.cancel);
                std::thread::spawn(move || {
                    let uncached = std::cell::Cell::new(false);
                    let result =
                        preview_sched::guarded(|| match (&target.archive, &target.session) {
                            (Some(a), _) if !a.file => Preview::Info(
                                crate::i18n::t("압축 파일 안의 폴더", "Folder in an archive")
                                    .into(),
                            ),
                            (Some(a), _) => away_note(&away, &a.sess.path).unwrap_or_else(|| {
                                // 4 bytes past the shown part: a split 4-byte char still leaves the cut visible
                                let max = preview::Limits::PREVIEW.max_bytes as u64 + 4;
                                archive_entry_preview(
                                    &a.sess, &a.inner, &a.name, &runner, max, &cancel,
                                )
                            }),
                            (None, Some(sess)) => {
                                remote_ops::preview(sess, &target.path, preview::Limits::PREVIEW)
                            }
                            (None, None) => {
                                let (p, keep_out) = read_local(
                                    &away,
                                    &crate::cloud::is_not_downloaded,
                                    &runner,
                                    hook.as_ref(),
                                    &target.path,
                                    &cancel,
                                );
                                uncached.set(keep_out);
                                p
                            }
                        });
                    // a failed hook is not cached: it may work next time
                    let key = key.filter(|_| !uncached.get());
                    let _ = tx.send((id, target, result, key, PreviewRead::Shown(w)));
                });
            } else if st.workers.locked() && st.shown_for_wanted().is_none() {
                // say why nothing comes, instead of "reading" forever
                st.shown = Some((
                    target,
                    Preview::Info(
                        crate::i18n::t(
                            "이전 미리보기 읽기가 끝나지 않아 기다리는 중 (느린 디스크·마운트)",
                            "Waiting: earlier preview reads have not ended (slow disk or mount)",
                        )
                        .into(),
                    ),
                ));
                changed = true;
            }
        }
        if visible
            && self.viewer.is_none()
            && self.preview.shown_for_wanted().is_some()
            && self.preview.wanted_at.elapsed() >= self.preview.ahead_delay
        {
            self.start_read_ahead();
        }
        changed
    }

    /// The cursor entry's cache key when it is a plain local file.
    fn preview_key(&self, target: &PreviewTarget) -> Option<CacheKey> {
        let panel = self.active_panel();
        if panel.loading.is_some() {
            return None;
        }
        let c = Self::local_file_candidate(panel, panel.current()?)?;
        let rule = hook_for(&self.settings.preview, target).map(|h| h.id());
        (c.path == target.path).then(|| c.key.with_rule(rule))
    }

    /// A local, plain-file entry as something to read and cache.
    fn local_file_candidate(panel: &Panel, e: &crate::panel::Entry) -> Option<Candidate> {
        if e.kind != EntryKind::File
            || panel.location.session().is_some()
            || panel.location.is_archive()
        {
            return None;
        }
        // the same path preview_target reads, so cache keys match it
        let path = panel.entry_path(e);
        let key = CacheKey::new(path.clone(), e.size, e.modified)?;
        Some(Candidate { path, key })
    }

    /// The idle screen reads the file below the cursor, then the one above.
    fn start_read_ahead(&mut self) {
        let panel = self.active_panel();
        if panel.loading.is_some()
            || self.trash_views[self.active].is_some()
            // the cursor of the popup moves, not the one of the panel behind it
            || self.jump.is_some()
            // (asked on every tick: before anything is gathered)
            || self.preview.preloader.busy(self.preview.now())
        {
            return;
        }
        let at = panel.cursor;
        let cands: Vec<Candidate> = [at.checked_add(1), at.checked_sub(1)]
            .into_iter()
            .flatten()
            .filter_map(|i| panel.entries.get(i))
            .filter_map(|e| Self::local_file_candidate(panel, e))
            // a hook runs only for the shown file, never ahead of the cursor
            .filter(|c| self.settings.preview.find(&c.path).is_none())
            .collect();
        let st = &mut self.preview;
        let now = st.now();
        let Some((r, c)) = st.preloader.next(&cands, &st.cache, now, st.stuck_after) else {
            return;
        };
        let (id, tx) = (st.latest_id, st.tx.clone());
        let runner = Arc::clone(&self.preview_runner);
        let away = Arc::clone(&self.away);
        std::thread::spawn(move || {
            let mut key = Some(c.key);
            let result = preview_sched::guarded(|| {
                let p = away_note(&away, &c.path).unwrap_or_else(|| runner(&c.path));
                if is_away_note(&p) {
                    key = None;
                }
                p
            });
            let target = PreviewTarget {
                path: c.path,
                session: None,
                archive: None,
            };
            let _ = tx.send((id, target, result, key, PreviewRead::Ahead(r)));
        });
    }

    /// An editor wants the terminal: at once for one a key asked for; the
    /// one for a downloaded copy only once nothing is open that would take
    /// what is typed (an idle tool window over the panels does not count), so
    /// that the editor does not get it.
    pub fn has_pending_edit(&self) -> bool {
        // the editor the commit form itself asked for is not held by it
        let from_the_form = self.git_write.editing.is_some() && self.staying();
        (self.pending_edit.is_some() && (self.terminal_free() || from_the_form))
            || self.edit_is_late()
    }

    /// The editor to start next comes from a worker's answer, long after the
    /// key: what has been typed since is not for it.
    pub fn edit_is_late(&self) -> bool {
        self.pending_edit.is_none()
            && self.terminal_free()
            && self
                .waiting_edit
                .as_ref()
                .is_some_and(|w| self.clear_for(w))
    }

    /// Nothing is open that was not already there when `w` was asked for.
    fn clear_for(&self, w: &WaitingEdit) -> bool {
        let asked_here = w.from_viewer
            && self
                .viewer
                .as_ref()
                .is_some_and(|v| v.path == w.ctx.remote && v.input.is_none());
        let allowed = if asked_here { VIEWER_WINDOW } else { 0 };
        self.windows_in_the_way() & !allowed == 0
    }

    /// The OSC 52 sequence queued by [`App::copy_path`], for the main loop to
    /// write between frames (a frontend without a terminal just never calls it).
    pub fn take_osc52(&mut self) -> Option<Vec<u8>> {
        self.osc_out.pop_front()
    }

    fn spawn_perm<F>(&mut self, busy_msg: String, what: String, work: F)
    where
        F: FnOnce(Arc<AtomicBool>) -> PermResult + Send + 'static,
    {
        if self.perm.is_some() {
            self.status = Some(
                crate::i18n::t(
                    "이전 권한/소유자 작업이 아직 진행 중",
                    "A permission/owner operation is already running",
                )
                .into(),
            );
            return;
        }
        if let Ok(mut log) = self.perm_failed.lock() {
            log.clear();
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let started = std::thread::Builder::new()
            .name("hdir-perm".into())
            .spawn(move || {
                let _ = tx.send(work(cancel_bg));
            });
        match started {
            Ok(_) => {
                let row = self.beside_row(what);
                self.perm = Some(PermJob { row, cancel, rx });
                self.status = Some(busy_msg);
            }
            Err(e) => {
                self.status = Some(crate::tr!(
                    "작업 시작 실패: {e}",
                    "Failed to start task: {e}"
                ));
            }
        }
    }

    fn tick_perm(&mut self) -> bool {
        // quitting: the result is left for `quit_perm`, which prints it
        if !self.running {
            return false;
        }
        let Some(pm) = self.perm.as_ref() else {
            return false;
        };
        let res = match pm.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(row) = self.perm.take().map(|p| p.row) else {
            return false;
        };
        let mut left = 0;
        let (state, msg) = match res {
            Some(Ok(PermEnd::Done(m))) => (tasks::State::Done, m),
            Some(Ok(PermEnd::Partial { text, left: n })) => {
                left = n;
                (tasks::State::Partial, text)
            }
            Some(Ok(PermEnd::Cancelled(m))) => (tasks::State::Cancelled, m),
            Some(Err(e)) => (tasks::State::Failed, e),
            None => {
                let m = crate::i18n::t(
                    "권한/소유자 작업이 비정상 종료됨",
                    "Permission/owner worker stopped unexpectedly",
                );
                (tasks::State::Failed, m.into())
            }
        };
        let what = row.what.clone();
        self.queue.record(
            row.id,
            tasks::Kind::Perm,
            row.what,
            state,
            msg.clone(),
            left,
        );
        // taken however it ended: a cancelled one leaves nothing behind
        let mut details = self
            .perm_failed
            .lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default();
        // a server's answer with a line for each item: the rest are rows
        let msg = match msg.split_once('\n') {
            Some((first, rest)) => {
                details.extend(rest.lines().map(str::to_string));
                first.to_string()
            }
            None => msg,
        };
        if matches!(state, tasks::State::Failed | tasks::State::Partial) {
            let unnamed = details.is_empty();
            let mut failure = Failure::new(fail_glue::perm_failed_title(), msg.clone(), details);
            if unnamed {
                failure.items = vec![what];
            }
            if state == tasks::State::Partial {
                failure = failure.note(crate::i18n::t(
                    "일부만 처리되었을 수 있음",
                    "Part of it may be done already",
                ));
            }
            self.tell_failure(failure);
        }
        self.status = Some(msg);
        // also after a failure: the other items may be changed
        self.perm_reload = [true; 2];
        self.tick_perm_reload();
        true
    }

    /// Read the panels again that a permission change left to do, as soon as
    /// nothing is being loaded there.
    fn tick_perm_reload(&mut self) -> bool {
        let mut changed = false;
        for idx in 0..2 {
            if self.perm_reload[idx] && self.panels[idx].loading.is_none() {
                self.perm_reload[idx] = false;
                self.reload_panel_quiet(idx);
                changed = true;
            }
        }
        changed
    }

    fn selected_perm_targets(&self) -> (Vec<PathBuf>, Option<Arc<RemoteSession>>) {
        let panel = self.active_panel();
        let remote = panel.location.session().cloned();
        let names = self.selected_or_current();
        let paths = names
            .iter()
            .map(|n| {
                if remote.is_some() {
                    crate::clipboard::full_path(&panel.cwd, n, true)
                } else {
                    panel.path_of(n)
                }
            })
            .collect();
        (paths, remote)
    }

    /// Quick execute permission toggle (+x / -x) on selected or cursor entries.
    fn run_toggle_exec(&mut self) {
        if !crate::perms::panel_caps(&self.active_panel().location).chmod {
            self.status = Some(
                crate::i18n::t(
                    "현재 패널에서는 실행 권한 토글을 지원하지 않음",
                    "Execute permission toggle is not supported on this panel",
                )
                .into(),
            );
            return;
        }
        let (paths, remote) = self.selected_perm_targets();
        if paths.is_empty() {
            return;
        }
        let n = paths.len();
        let what = perm_what("+x/-x", &paths);
        let log = Arc::clone(&self.perm_failed);
        self.spawn_perm(
            crate::i18n::t("실행 권한 변경 중…", "Toggling execute permission…").into(),
            what,
            move |cancel| {
                let (ko, en) = ("실행 권한 전환", "Execute toggle");
                match remote {
                    Some(sess) => server_perm_end(
                        crate::remote_ops::toggle_exec(&sess, &paths, &cancel),
                        ko,
                        en,
                        crate::tr!(
                            "{n}개 항목 실행 권한 전환 완료",
                            "Toggled execute permission on {n} item(s)"
                        ),
                    ),
                    None => local_perm_end(
                        fail_glue::keep_failed(&log, crate::perms::local_toggle_exec(&paths)?),
                        ko,
                        en,
                    ),
                }
            },
        );
    }

    /// Open `chmod` input dialog for selected or cursor entries.
    fn open_chmod(&mut self) {
        if !crate::perms::panel_caps(&self.active_panel().location).chmod {
            self.status = Some(
                crate::i18n::t(
                    "현재 패널에서는 chmod를 지원하지 않음",
                    "chmod is not supported on this panel",
                )
                .into(),
            );
            return;
        }
        let (paths, remote) = self.selected_perm_targets();
        if paths.is_empty() {
            return;
        }
        let initial = self
            .active_panel()
            .current()
            .filter(|e| e.mode != 0)
            .map(|e| format!("{:04o}", e.mode & 0o7777))
            .unwrap_or_else(|| "0644".to_string());
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("권한 변경 (chmod)", "Change permissions (chmod)"),
                crate::i18n::t(
                    "8진수/rwx [-R 재귀] (예: 755, 644 -R):",
                    "Octal/rwx [-R recursive] (e.g. 755, 644 -R):",
                ),
                &initial,
            ),
            PendingAction::Chmod { paths, remote },
        ));
    }

    /// Open `chown` input dialog for selected or cursor entries.
    fn open_chown(&mut self) {
        if !crate::perms::panel_caps(&self.active_panel().location).chown {
            self.status = Some(
                crate::i18n::t(
                    "현재 패널에서는 chown을 지원하지 않음",
                    "chown is not supported on this panel",
                )
                .into(),
            );
            return;
        }
        let (paths, remote) = self.selected_perm_targets();
        if paths.is_empty() {
            return;
        }
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("소유자 변경 (chown)", "Change owner (chown)"),
                crate::i18n::t(
                    "소유자[:그룹] [-R 재귀] (예: user:group):",
                    "owner[:group] [-R recursive] (e.g. user:group):",
                ),
                "",
            ),
            PendingAction::Chown { paths, remote },
        ));
    }

    /// Open `ln -s` dialog creating a symlink in the opposite panel (or active
    /// panel when the opposite panel is on a different host/type) pointing to
    /// the cursor entry.
    fn open_make_symlink(&mut self) {
        let active = self.active_panel();
        if !crate::perms::panel_caps(&active.location).symlink {
            self.status = Some(
                crate::i18n::t(
                    "현재 패널에서는 심볼릭 링크 생성을 지원하지 않음",
                    "Creating symbolic links is not supported on this panel",
                )
                .into(),
            );
            return;
        }
        let Some(entry) = active.current() else {
            return;
        };
        if entry.kind == EntryKind::Parent {
            return;
        }
        let remote = active.location.session().cloned();
        let target = if remote.is_some() {
            crate::clipboard::full_path(&active.cwd, &entry.os_name, true)
        } else {
            active.path_of(&entry.os_name)
        };
        let other = &self.panels[1 - self.active];
        let same_side = match (&active.location, &other.location) {
            (Location::Local, Location::Local) => true,
            (Location::Remote(a), Location::Remote(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let (dest_dir, suggested) = if same_side && other.cwd != active.cwd {
            (other.cwd.clone(), entry.name.clone())
        } else {
            (active.cwd.clone(), format!("{}.link", entry.name))
        };
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("심볼릭 링크 생성 (ln -s)", "Create symbolic link (ln -s)"),
                &crate::tr!(
                    "대상: {} → 링크 이름 ({}):",
                    "Target: {} → Link name ({}):",
                    target.display(),
                    dest_dir.display()
                ),
                &suggested,
            ),
            PendingAction::MakeSymlink {
                target,
                dest_dir,
                remote,
            },
        ));
    }

    /// Alt+F5: prompt for destination `.zip` or `.tar.gz` and pack selected items.
    fn open_pack(&mut self) {
        if self.pack.is_some() {
            self.status = Some(
                crate::i18n::t(
                    "이전 압축 작업이 아직 진행 중",
                    "An archive creation is already running",
                )
                .into(),
            );
            return;
        }
        let active = self.active_panel();
        if active.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 압축 생성을 아직 지원하지 않음",
                    "Creating archives from a remote panel is not supported yet",
                )
                .into(),
            );
            return;
        }
        let names = self.selected_or_current();
        if names.is_empty() {
            return;
        }
        let sources: Vec<PathBuf> = names.iter().map(|n| active.path_of(n)).collect();
        let active_cwd = active.cwd.clone();
        let other = &self.panels[1 - self.active];
        let dest_dir = if !other.location.is_remote()
            && !other.location.is_archive()
            && !other.location.is_list()
        {
            other.cwd.clone()
        } else {
            active_cwd.clone()
        };
        let suggested = dest_dir.join(crate::archive::default_archive_name(&sources, &active_cwd));
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t(
                    "압축 생성 (.zip / .tar.gz)",
                    "Create archive (.zip / .tar.gz)",
                ),
                crate::i18n::t("대상 파일:", "Destination:"),
                &suggested.to_string_lossy(),
            ),
            PendingAction::Pack { sources, dest_dir },
        ));
    }

    fn start_pack(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        kind: crate::archive::Kind,
        overwrite: bool,
    ) {
        if self.pack.is_some() {
            self.status = Some(
                crate::i18n::t(
                    "이전 압축 작업이 아직 진행 중",
                    "An archive creation is already running",
                )
                .into(),
            );
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let dest_bg = dest.clone();
        let lines = crate::job_window::Sink::default();
        let lines_bg = lines.clone();
        let started = std::thread::Builder::new()
            .name("hdir-pack".into())
            .spawn(move || {
                let res = crate::archive_io::create_archive(
                    &dest_bg,
                    &sources,
                    kind,
                    overwrite,
                    &cancel_bg,
                    {
                        let mut last = String::new();
                        move |name: &str, _| {
                            if name != last {
                                lines_bg.push(
                                    crate::job_window::Mark::Done,
                                    std::path::Path::new(name),
                                );
                                last = name.to_string();
                            }
                        }
                    },
                );
                let _ = tx.send(res);
            });
        match started {
            Ok(_) => {
                let row = self.beside_row(crate::platform::shown(&dest));
                self.watch_pack(row.id, lines);
                self.pack = Some(PackJob {
                    row,
                    cancel,
                    rx,
                    dest,
                });
                self.status = Some(
                    crate::i18n::t(
                        "압축 생성 중… (Esc 취소)",
                        "Creating archive… (Esc to cancel)",
                    )
                    .into(),
                );
            }
            Err(e) => {
                let msg = crate::tr!("압축 생성 실패: {e}", "Archive failed: {e}");
                let failure = Failure::new(pack_failed_title(), msg.clone(), Vec::new());
                self.tell_failure(fail_glue::about(failure, &[dest], ""));
                self.status = Some(msg);
            }
        }
    }

    fn tick_pack(&mut self) -> bool {
        let Some(pk) = self.pack.as_ref() else {
            return false;
        };
        let res = match pk.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(PackJob { row, dest, .. }) = self.pack.take() else {
            return false;
        };
        let left = match &res {
            Some(Ok(Some(report))) => report.skipped,
            _ => 0,
        };
        if matches!(res, Some(Ok(Some(_)))) {
            self.du_changed();
            self.reload_panel_quiet(0);
            self.reload_panel_quiet(1);
        }
        let (state, msg) = pack_ending(res, &dest);
        self.queue.record(
            row.id,
            tasks::Kind::Archive,
            row.what,
            state,
            msg.clone(),
            left,
        );
        if matches!(state, tasks::State::Failed | tasks::State::Partial) {
            let failure = Failure::new(pack_failed_title(), msg.clone(), Vec::new());
            self.tell_failure(fail_glue::about(failure, &[dest], ""));
        }
        self.status = Some(msg);
        true
    }

    /// Alt+E: open the active panel's folder in the configured (or default) IDE.
    fn open_in_ide(&mut self) {
        let panel = self.active_panel();
        if panel.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 IDE를 열 수 없음",
                    "Cannot open an IDE on a remote panel",
                )
                .into(),
            );
            return;
        }
        if panel.location.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "검색 결과 목록에서는 IDE를 열 수 없음",
                    "Cannot open an IDE on a search result list",
                )
                .into(),
            );
            return;
        }
        let cwd = panel.cwd.clone();
        if let Err(msg) = crate::platform::plain_only(&cwd) {
            self.status = Some(msg);
            return;
        }
        let path_env = std::env::var_os("PATH");
        let ide_cmd = self.settings.ide.clone().or_else(|| {
            launcher::find_default_ide(|p| crate::clipboard::on_path(p, path_env.as_deref()))
                .map(str::to_owned)
        });
        let Some(cmd) = ide_cmd else {
            self.status = Some(
                crate::i18n::t(
                    "설치된 IDE를 찾을 수 없음 (config.toml의 ide 설정 참고)",
                    "No IDE found (see ide setting in config.toml)",
                )
                .into(),
            );
            return;
        };
        let argv = match launcher::ide_argv(&cmd, &cwd) {
            Ok(a) => a,
            Err(e) => {
                self.status = Some(e);
                return;
            }
        };
        let started = self.launcher.spawn_detached(&argv, &cwd);
        if let Err(e) = &started {
            self.tell_not_started(&cmd, e);
        }
        self.status = Some(match started {
            Ok(()) => crate::tr!("IDE로 열기: {cmd}", "Opened in IDE: {cmd}"),
            Err(e) => crate::tr!("IDE 실행 실패: {e}", "Failed to open IDE: {e}"),
        });
    }

    /// Alt+N: open a new terminal window at the active panel's folder.
    fn open_in_terminal(&mut self) {
        let panel = self.active_panel();
        if panel.location.is_remote() {
            self.status = Some(
                crate::i18n::t(
                    "원격 패널에서는 새 터미널을 열 수 없음",
                    "Cannot open a terminal on a remote panel",
                )
                .into(),
            );
            return;
        }
        if panel.location.is_list() {
            self.status = Some(
                crate::i18n::t(
                    "검색 결과 목록에서는 새 터미널을 열 수 없음",
                    "Cannot open a terminal on a search result list",
                )
                .into(),
            );
            return;
        }
        let cwd = panel.cwd.clone();
        self.open_terminal_at(cwd);
    }

    fn open_terminal_at(&mut self, cwd: PathBuf) {
        if let Err(msg) = crate::platform::plain_only(&cwd) {
            self.status = Some(msg);
            return;
        }
        let path_env = std::env::var_os("PATH");
        let argv = match launcher::terminal_argv(
            launcher::TargetOs::current(),
            self.settings.terminal.as_deref(),
            &cwd,
            |p| crate::clipboard::on_path(p, path_env.as_deref()),
        ) {
            Ok(a) => a,
            Err(e) => {
                self.status = Some(e);
                return;
            }
        };
        let name = argv[0].to_string_lossy().into_owned();
        let started = self.launcher.spawn_detached(&argv, &cwd);
        if let Err(e) = &started {
            self.tell_not_started(&name, e);
        }
        self.status = Some(match started {
            Ok(()) => crate::tr!("새 터미널 열기: {name}", "Opened terminal: {name}"),
            Err(e) => crate::tr!("터미널 실행 실패: {e}", "Failed to open terminal: {e}"),
        });
    }

    fn cursor_local_file(&self, idx: usize) -> Result<(String, PathBuf), String> {
        let p = &self.panels[idx];
        if p.location.is_remote() {
            return Err(crate::i18n::t(
                "원격 파일 체크섬은 아직 지원하지 않음",
                "Remote file checksums are not supported yet",
            )
            .to_string());
        }
        if p.location.is_archive() {
            return Err(crate::i18n::t(
                "압축 파일 안의 항목은 체크섬을 계산할 수 없음",
                "Cannot calculate checksum inside an archive",
            )
            .to_string());
        }
        let Some(entry) = p.current() else {
            return Err(crate::i18n::t("선택된 파일 없음", "No file selected").to_string());
        };
        if matches!(entry.kind, EntryKind::Dir | EntryKind::Parent) {
            return Err(crate::i18n::t(
                "폴더는 체크섬을 계산할 수 없음",
                "Cannot calculate checksum of a folder",
            )
            .to_string());
        }
        if matches!(entry.kind, EntryKind::Symlink { .. }) {
            return Err(crate::i18n::t(
                "심볼릭 링크는 체크섬을 계산할 수 없음",
                "Cannot calculate checksum of a symlink",
            )
            .to_string());
        }
        let path = p.entry_path(entry);
        Ok((entry.name.clone(), path))
    }

    /// What a result about the file at `path` is shown under.
    fn checksum_source(name: String, path: &Path) -> crate::checksum::Source {
        crate::checksum::Source {
            name,
            folder: path
                .parent()
                .map(crate::platform::shown)
                .unwrap_or_default(),
        }
    }

    fn start_checksum_single(&mut self) {
        let (name, path) = match self.cursor_local_file(self.active) {
            Ok(v) => v,
            Err(msg) => {
                self.status = Some(msg);
                return;
            }
        };
        let status = crate::tr!(
            "체크섬 계산 중: {name}… (Esc 취소)",
            "Calculating checksum: {name}… (Esc to cancel)"
        );
        let what = name.to_string();
        let source = Self::checksum_source(name, &path);
        self.spawn_checksum(status, what, move |cancel| ChecksumResult::Single {
            source,
            result: crate::checksum::hash_file(&path, cancel, |_| {}).map_err(|e| e.to_string()),
        });
    }

    /// Run `work` on a thread in place of the checksum running now.
    fn spawn_checksum(
        &mut self,
        status: String,
        what: String,
        work: impl FnOnce(&AtomicBool) -> ChecksumResult + Send + 'static,
    ) {
        if let Some(prev) = self.checksum.take() {
            let asked = prev.cancel.swap(true, Ordering::Relaxed);
            // its result is dropped from here on: what it already sent is
            // how it ended
            let (end, replaced) = match prev.rx.try_recv() {
                Ok(msg) => (checksum_end(Some(&msg)), false),
                Err(TryRecvError::Disconnected) => (checksum_end(None), false),
                Err(TryRecvError::Empty) => {
                    let note = crate::i18n::t("체크섬 계산 취소됨", "Checksum cancelled");
                    ((tasks::State::Cancelled, note.into()), !asked)
                }
            };
            let id = prev.row.id;
            self.record_beside(prev.row, tasks::Kind::Checksum, end.0, &end.1);
            if replaced {
                self.queue.not_a_problem(id);
            }
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("hdir-checksum".into())
            .spawn(move || {
                let _ = tx.send(work(&cancel_bg));
            });
        self.status = Some(match spawned {
            Ok(_) => {
                let row = self.beside_row(what);
                self.checksum = Some(ChecksumJob { row, cancel, rx });
                status
            }
            Err(e) => crate::tr!("체크섬 계산 실패: {e}", "Checksum failed: {e}"),
        });
    }

    fn start_checksum_compare(&mut self) {
        let (left_name, left_path) = match self.cursor_local_file(0) {
            Ok(v) => v,
            Err(msg) => {
                self.status = Some(msg);
                return;
            }
        };
        let (right_name, right_path) = match self.cursor_local_file(1) {
            Ok(v) => v,
            Err(msg) => {
                self.status = Some(msg);
                return;
            }
        };
        let status = crate::i18n::t(
            "양쪽 파일 체크섬 비교 중… (Esc 취소)",
            "Comparing file checksums… (Esc to cancel)",
        );
        let what = format!("{left_name} ↔ {right_name}");
        // one of the two is out of sight: the names first, they must show
        let status = if self.other_panel_hidden() {
            let short = |name: &str| crate::dialog::middle(name, 22);
            format!("{} ↔ {} · {status}", short(&left_name), short(&right_name))
        } else {
            status.to_string()
        };
        let left = Self::checksum_source(left_name, &left_path);
        let right = Self::checksum_source(right_name, &right_path);
        self.spawn_checksum(status, what, move |cancel| {
            use crate::checksum::Side;
            let result = crate::checksum::compare_files(&left_path, &right_path, cancel, |_, _| {});
            let result = result.map_err(|failed| {
                let told: Vec<String> = failed
                    .into_iter()
                    .map(|(side, e)| {
                        let (tag, name) = match side {
                            Side::Left => ("L", &left.name),
                            Side::Right => ("R", &right.name),
                        };
                        format!("[{tag}] {}: {e}", crate::dialog::middle(name, 30))
                    })
                    .collect();
                told.join(" / ")
            });
            ChecksumResult::Compare {
                left,
                right,
                result,
            }
        });
    }

    /// Show the oldest finished checksum, once nothing else is open: it
    /// must not take the keys meant for another window.
    fn show_checksum(&mut self) -> bool {
        if !self.calm() || self.leader.is_some() {
            return false;
        }
        let Some((dlg, pending, status)) = self.pending_checksum.pop_front() else {
            return false;
        };
        self.dialog = Some((dlg, pending));
        // another message (what the window that closed said) stays
        if status.is_some() || self.status.as_deref() == Some(checksum_waits_msg()) {
            self.status = status;
        }
        true
    }

    fn tick_checksum(&mut self) -> bool {
        let changed = self.show_checksum();
        let Some(job) = self.checksum.as_ref() else {
            return changed;
        };
        let msg = match job.rx.try_recv() {
            Ok(m) => Some(m),
            Err(TryRecvError::Empty) => return changed,
            Err(TryRecvError::Disconnected) => None,
        };
        let Some(row) = self.checksum.take().map(|c| c.row) else {
            return changed;
        };
        let (state, note) = checksum_end(msg.as_ref());
        self.record_beside(row, tasks::Kind::Checksum, state, &note);
        // a result is shown in its window; anything else in the status line
        if state == tasks::State::Failed {
            self.tell_failure(Failure::new(
                crate::i18n::t("체크섬 실패", "Checksum failed"),
                note.clone(),
                Vec::new(),
            ));
        }
        if state != tasks::State::Done {
            self.status = Some(note.clone());
        }
        let Some(msg) = msg else {
            return true;
        };
        let show = |app: &mut App, dlg: Dialog, pending: PendingAction, status: Option<String>| {
            app.pending_checksum.push_back((dlg, pending, status));
            app.status = None;
            if !app.show_checksum() {
                app.status = Some(checksum_waits_msg().into());
            }
        };
        match msg {
            ChecksumResult::Single {
                source,
                result: Ok(Some(d)),
            } => {
                let list = crate::checksum::single_lines(&source, &d);
                let opts = vec![
                    crate::i18n::t("SHA-256 복사", "Copy SHA-256").to_string(),
                    crate::i18n::t("MD5 복사", "Copy MD5").to_string(),
                    crate::i18n::t("닫기", "Close").to_string(),
                ];
                show(
                    self,
                    Dialog::choice_with_default(
                        crate::i18n::t("체크섬 (SHA-256 / MD5)", "Checksums (SHA-256 / MD5)"),
                        list.lines,
                        opts,
                        0,
                    )
                    .cut_lines(list.cut)
                    .spare_lines(list.spare),
                    PendingAction::Checksum {
                        sha256: d.sha256,
                        md5: d.md5,
                    },
                    None,
                );
            }
            ChecksumResult::Compare {
                left,
                right,
                result: Ok(Some((l, r))),
            } => {
                let (_, list) = crate::checksum::compare_lines(&left, &l, &right, &r);
                let opts = vec![
                    crate::i18n::t("L SHA-256 복사", "Copy L SHA-256").to_string(),
                    crate::i18n::t("L MD5 복사", "Copy L MD5").to_string(),
                    crate::i18n::t("닫기", "Close").to_string(),
                ];
                let status = Some(note);
                show(
                    self,
                    Dialog::choice_with_default(
                        crate::i18n::t("체크섬 비교", "Compare checksums"),
                        list.lines,
                        opts,
                        2,
                    )
                    .cut_lines(list.cut)
                    .spare_lines(list.spare),
                    PendingAction::Checksum {
                        sha256: l.sha256,
                        md5: l.md5,
                    },
                    status,
                );
            }
            // said already
            _ => {}
        }
        true
    }

    fn copy_raw_text(&mut self, text: &str, ok_status: String) {
        use crate::clipboard::{self as clip, Method};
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
                    self.osc_out.push_back(bytes);
                    self.status = Some(ok_status);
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
                struct Busy(Arc<AtomicBool>);
                impl Drop for Busy {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::SeqCst);
                    }
                }
                let busy = Busy(Arc::clone(&self.clip_busy));
                let data = clip::encode_stdin(cmd.encoding, text);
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
                self.status = Some(match started {
                    Ok(_) => ok_status,
                    Err(e) => crate::tr!("클립보드 복사 실패: {e}", "Clipboard copy failed: {e}"),
                });
            }
        }
    }

    /// Ctrl+Insert / Alt+C: copy the full paths of the selection (else the
    /// cursor entry) to the clipboard. A remote panel copies the remote path.
    fn copy_path(&mut self) {
        use crate::clipboard::{JoinSep, PathFormat};
        self.copy_paths_as(PathFormat::Absolute, JoinSep::Newline);
    }

    /// Alt+W: open a menu to copy paths in another format and separator.
    fn open_copy_path_menu(&mut self) {
        use crate::clipboard::{JoinSep, PathFormat};
        if self.selected_or_current().is_empty() {
            return;
        }
        let remote_host = self
            .active_panel()
            .location
            .session()
            .map(|s| s.name.clone());
        let mut choices = vec![
            (PathFormat::Absolute, JoinSep::Newline),
            (PathFormat::Absolute, JoinSep::Space),
            (PathFormat::Relative, JoinSep::Newline),
            (PathFormat::Relative, JoinSep::Space),
            (PathFormat::Name, JoinSep::Newline),
            (PathFormat::Name, JoinSep::Space),
        ];
        let mut items = vec![
            crate::i18n::t("절대 경로 (줄바꿈)", "Absolute path (newline)").to_string(),
            crate::i18n::t("절대 경로 (공백)", "Absolute path (space)").to_string(),
            crate::i18n::t("상대 경로 (줄바꿈)", "Relative path (newline)").to_string(),
            crate::i18n::t("상대 경로 (공백)", "Relative path (space)").to_string(),
            crate::i18n::t("파일명만 (줄바꿈)", "File name only (newline)").to_string(),
            crate::i18n::t("파일명만 (공백)", "File name only (space)").to_string(),
        ];
        if let Some(host) = remote_host {
            choices.push((PathFormat::Remote, JoinSep::Newline));
            choices.push((PathFormat::Remote, JoinSep::Space));
            items.push(crate::tr!(
                "원격 {host}:/경로 (줄바꿈)",
                "Remote {host}:/path (newline)"
            ));
            items.push(crate::tr!(
                "원격 {host}:/경로 (공백)",
                "Remote {host}:/path (space)"
            ));
        }
        self.status = None;
        self.menu = Some(OpenMenu {
            menu: Menu::new(crate::i18n::t("경로 복사", "Copy path"), items, 0),
            kind: MenuKind::CopyPath(choices),
        });
    }

    fn copy_paths_as(
        &mut self,
        format: crate::clipboard::PathFormat,
        sep: crate::clipboard::JoinSep,
    ) {
        use crate::clipboard::{self as clip, BadPath, Method, PathFormat};
        let names = self.selected_or_current();
        if names.is_empty() {
            return;
        }
        let panel = self.active_panel();
        let remote_host = panel.location.session().map(|s| s.name.clone());
        let cwd = panel.cwd.clone();

        // For local panels, refuse Windows alias paths (trailing dot/space or \\?\)
        // so plain-text clipboard content never names a different item.
        if remote_host.is_none() {
            for n in &names {
                let p = panel.path_of(n);
                if let Err(msg) = crate::platform::plain_only(&p) {
                    self.status = Some(msg);
                    return;
                }
            }
        }

        // Local Relative needs project_root (.git walk), which calls stat(); run it
        // off the UI thread so slow NFS/SMB mounts never freeze the UI.
        if format == PathFormat::Relative && remote_host.is_none() {
            let method = clip::decide(self.settings.clipboard, &self.clip_env);
            if matches!(method, Method::Unavailable) {
                self.status = Some(
                    crate::i18n::t(
                        "사용할 수 있는 클립보드 명령이 없음 (clipboard = \"osc52\" 참고)",
                        "No clipboard command available (see clipboard = \"osc52\")",
                    )
                    .into(),
                );
                return;
            }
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
            let runner = Arc::clone(&self.clip_runner);
            let tx = self.spawn_tx.clone();
            let osc_tx = self.clip_osc_tx.clone();
            let busy_flag = Arc::clone(&self.clip_busy);
            let n = names.len();
            let started = std::thread::Builder::new()
                .name("hdir-clipboard".into())
                .spawn(move || {
                    struct Busy(Arc<AtomicBool>);
                    impl Drop for Busy {
                        fn drop(&mut self) {
                            self.0.store(false, Ordering::SeqCst);
                        }
                    }
                    let _busy = Busy(busy_flag);
                    let base = clip::project_root(&cwd).unwrap_or_else(|| cwd.clone());
                    let mut formatted = Vec::with_capacity(names.len());
                    for name in &names {
                        match clip::format_path(&cwd, name, PathFormat::Relative, Some(&base), None)
                        {
                            Ok(s) => formatted.push(s),
                            Err(e) => {
                                let why = match e {
                                    BadPath::NotUtf8 => {
                                        crate::i18n::t("UTF-8이 아닌 이름", "a name is not UTF-8")
                                    }
                                    BadPath::Control => crate::i18n::t(
                                        "제어 문자가 든 이름",
                                        "a name has control characters",
                                    ),
                                };
                                let _ = tx.send(crate::tr!(
                                    "복사할 수 없음 ({why}): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                                    "Not copied ({why}): pasting could split lines or run commands"
                                ));
                                return;
                            }
                        }
                    }
                    let text = match clip::format_many(&formatted, sep) {
                        Ok(t) => t,
                        Err(_) => {
                            let _ = tx.send(
                                crate::i18n::t(
                                    "복사할 수 없음 (제어 문자가 든 이름): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                                    "Not copied (a name has control characters): pasting could split lines or run commands",
                                )
                                .into(),
                            );
                            return;
                        }
                    };
                    match method {
                        Method::Unavailable => {}
                        Method::Osc52(wrap) => match clip::emit(text.as_bytes(), wrap) {
                            Ok(bytes) => {
                                let _ = osc_tx.send((bytes, formatted.len()));
                            }
                            Err(clip::TooLarge) => {
                                let _ = tx.send(
                                    crate::i18n::t(
                                        "너무 많아 복사하지 않음 (OSC 52 한도 초과)",
                                        "Too much to copy (over the OSC 52 limit)",
                                    )
                                    .into(),
                                );
                            }
                        },
                        Method::Os(cmd) => {
                            let data = clip::encode_stdin(cmd.encoding, &text);
                            if let Err(e) = runner.run(&cmd, data) {
                                let _ = tx.send(crate::tr!(
                                    "클립보드 복사 실패: {e}",
                                    "Clipboard copy failed: {e}"
                                ));
                            }
                        }
                    }
                });
            self.status = Some(match started {
                Ok(_) => crate::tr!("{n}개 경로 복사 중…", "Copying {n} path(s)…"),
                Err(e) => {
                    self.clip_busy.store(false, Ordering::SeqCst);
                    crate::tr!("클립보드 복사 실패: {e}", "Clipboard copy failed: {e}")
                }
            });
            return;
        }

        let base = (format == PathFormat::Relative).then_some(cwd.as_path());
        let mut formatted = Vec::with_capacity(names.len());
        for n in &names {
            match clip::format_path(&cwd, n, format, base, remote_host.as_deref()) {
                Ok(s) => formatted.push(s),
                Err(e) => {
                    let why = match e {
                        BadPath::NotUtf8 => {
                            crate::i18n::t("UTF-8이 아닌 이름", "a name is not UTF-8")
                        }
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
            }
        }
        let text = match clip::format_many(&formatted, sep) {
            Ok(t) => t,
            Err(_) => {
                self.status = Some(
                    crate::i18n::t(
                        "복사할 수 없음 (제어 문자가 든 이름): 붙여 넣을 때 줄이 갈리거나 실행될 수 있음",
                        "Not copied (a name has control characters): pasting could split lines or run commands",
                    )
                    .into(),
                );
                return;
            }
        };
        self.send_to_clipboard(&text, formatted.len());
    }

    fn send_to_clipboard(&mut self, text: &str, n: usize) {
        self.put_on_clipboard(
            text,
            crate::tr!(
                "{n}개 경로를 터미널로 보냄 (OSC 52)",
                "Sent {n} path(s) to the terminal (OSC 52)"
            ),
            crate::tr!("{n}개 경로 복사", "Copied {n} path(s)"),
        );
    }

    /// Copy one value that is no path (an address).
    fn copy_value(&mut self, value: &str) {
        self.put_on_clipboard(
            value,
            crate::tr!(
                "{value}: 터미널로 보냄 (OSC 52)",
                "{value}: sent to the terminal (OSC 52)"
            ),
            crate::tr!("복사: {value}", "Copied {value}"),
        );
    }

    /// Put `text` on the clipboard; `sent` and `copied` say what was done.
    fn put_on_clipboard(&mut self, text: &str, sent: String, copied: String) {
        use crate::clipboard::{self as clip, Method};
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
                    self.osc_out.push_back(bytes);
                    self.status = Some(sent);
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
                let data = clip::encode_stdin(cmd.encoding, text);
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
                    Ok(_) => copied,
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

    /// `[ui]` settings, or what the toggle made of them this run.
    fn third_setting(&self) -> (config::ThirdColumn, u16) {
        let ui = &self.settings.ui;
        match self.third_override {
            Some(true) => (config::ThirdColumn::On, ui.third_column_min_width),
            Some(false) => (config::ThirdColumn::Off, ui.third_column_min_width),
            None => (ui.third_column, ui.third_column_min_width),
        }
    }

    /// Width the info column would have, whatever covers the screen: none in
    /// Dev mode or while a log follow, the shell or the monitor takes a
    /// panel's half.
    fn third_wanted_width(&self) -> u16 {
        let beside = self.monitor_beside() || (self.shell_shown() && !self.no_side());
        if self.mode != Mode::Classic || self.follow.is_some() || beside {
            return 0;
        }
        let (setting, min) = self.third_setting();
        ui::third_width(self.term_width, setting, min)
    }

    /// A full-screen view covers the panels (the column is part of them).
    fn third_covered(&self) -> bool {
        self.tree.is_some()
            || self.screen.as_ref().is_some_and(|s| !s.is_modal())
            || self.viewer.is_some()
            || self.search.is_some()
            || self.jump.is_some()
            || self.compare.is_some()
            || self.dircmp.is_some()
            || self.cleanup.is_some()
            || self.rename.is_some()
            || self.tool_full()
    }

    /// Width of the info column on screen now (0: not shown).
    fn third_width_now(&self) -> u16 {
        if self.third_covered() {
            0
        } else {
            self.third_wanted_width()
        }
    }

    /// The column's preview is worth computing. The viewer keeps the answer
    /// so that closing it on the same file needs no second read.
    fn third_preview_wanted(&self) -> bool {
        self.third_wanted_width() > 0
            && (self.viewer.is_some() || !self.third_covered())
            && !self.third_remote()
    }

    /// The active panel is an ssh one: reading a file there costs a round
    /// trip per cursor stop, which only Quick View (asked for) does.
    fn third_remote(&self) -> bool {
        self.active_panel().location.session().is_some()
    }

    /// What the commands of the info column depend on.
    fn third_situation(&self) -> crate::third::Situation {
        use crate::third::{Place, Situation};
        let in_trash = self.trash_views[self.active].is_some();
        let p = self.active_panel();
        let place = if p.location.is_archive() {
            Place::InArchive
        } else if p.location.session().is_none()
            && p.current().is_some_and(|e| {
                e.kind == EntryKind::File && crate::archive::kind_of(&e.name).is_some()
            })
        {
            Place::OnArchive
        } else {
            Place::Plain
        };
        Situation {
            ctx: if in_trash {
                Context::Trash
            } else {
                Context::Panel
            },
            selected: if in_trash { 0 } else { p.selected.len() },
            place,
            on_parent: !in_trash && p.current().is_some_and(|e| e.kind == EntryKind::Parent),
            other_local: matches!(self.other_panel().location, Location::Local),
        }
    }

    /// The `(key, label)` rows of the info column.
    fn third_commands(&self) -> Vec<(String, String)> {
        crate::third::context_commands(
            &self.settings.keymap,
            &self.settings.leader,
            &self.third_situation(),
            &|a| {
                let (here, other) = (self.active_panel(), self.other_panel());
                third_refused(
                    a,
                    (here.location.is_archive(), other.location.is_archive()),
                    (here.is_list(), other.is_list()),
                )
            },
        )
    }

    fn toggle_third_column(&mut self) {
        if self.mode != Mode::Classic {
            self.status = Some(
                crate::i18n::t(
                    "정보 열은 클래식 화면에만 있음",
                    "The info column is only in the Classic screen",
                )
                .into(),
            );
            return;
        }
        let (setting, min) = self.third_setting();
        let on = ui::third_width(self.term_width, setting, min) > 0;
        self.third_override = Some(!on);
        // what the screen does now, not what was asked for
        self.status = Some(if on {
            crate::i18n::t("정보 열 꺼짐", "Info column off").into()
        } else if self.third_width_now() > 0 {
            crate::i18n::t("정보 열 켜짐", "Info column on").into()
        } else {
            crate::i18n::t(
                "정보 열 켬 (지금은 창 너비나 화면 때문에 숨겨짐)",
                "Info column on (hidden for now: window width or screen)",
            )
            .into()
        });
        self.preview_refresh();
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

    /// Full screen: asked for, or the window is too narrow for two halves
    /// (then the panels show while the command line or the quick filter,
    /// which have the keys, are open).
    fn follow_full(&self) -> bool {
        self.follow
            .as_ref()
            .is_some_and(|f| f.full || (self.no_side() && !self.follow_makes_way()))
    }

    /// A narrow window shows the panels, not the pane, while an input line
    /// below them is open.
    fn follow_makes_way(&self) -> bool {
        self.cmdline.is_some() || self.filter_input.is_some()
    }

    /// The pane has the keys: full screen, or the focus is on it.
    fn follow_takes_keys(&self) -> bool {
        self.follow.is_some()
            && (self.follow_full() || self.follow.as_ref().is_some_and(|f| f.focused))
    }

    /// Shift+F3 / Alt+V: follow the cursor file. Another file switches the
    /// pane to it; the same file, or no file to follow here, closes it.
    fn toggle_follow(&mut self) {
        let loc = &self.active_panel().location;
        let here = if self.trash_views[self.active].is_some() {
            Err(crate::i18n::t(
                "휴지통에서는 로그를 따라갈 수 없음",
                "Cannot follow a log in the trash view",
            ))
        } else if loc.is_archive() {
            Err(crate::i18n::t(
                "압축 파일 안의 파일은 따라갈 수 없음",
                "Cannot follow a file inside an archive",
            ))
        } else {
            let session = loc.session().cloned();
            self.current_file()
                .map(|p| (session, p))
                .ok_or(crate::i18n::t(
                    "따라갈 파일을 고르세요 (폴더는 안 됨)",
                    "Choose a file to follow (not a folder)",
                ))
        };
        // by name alone: asking the disk could block the screen
        let open = self.follow.as_mut();
        match here {
            Ok((session, path)) => {
                self.status = None;
                match open {
                    Some(f) if f.same_file(session.as_ref(), &path) => {
                        // the panel's session, should it be a newer one
                        f.session = session;
                        // the same file closes it, unless the follow had
                        // ended: then the key starts it again
                        if f.can_reopen() {
                            if let Err(why) = f.reopen() {
                                self.status = Some(why.into());
                            }
                        } else {
                            self.close_follow();
                        }
                    }
                    // too many stopped local workers still hang (a mount that
                    // does not answer): another would only add to them
                    _ if session.is_none()
                        && let Some(why) = crate::follow_src::local_blocked() =>
                    {
                        self.status = Some(why.into());
                    }
                    // the old pane's worker stops as it is dropped
                    _ => {
                        self.du = None;
                        self.monitor = None;
                        self.docker = None;
                        self.services = None;
                        self.packages = None;
                        self.close_cron();
                        self.git = None;
                        self.follow = Some(FollowPane::open_on(session, path));
                    }
                }
            }
            Err(why) if open.is_none() => self.status = Some(why.into()),
            // nothing here to switch to
            Err(_) => self.close_follow(),
        }
    }

    fn close_follow(&mut self) {
        self.follow = None;
    }

    /// While the focus is on the file panel and the pane is beside it: Tab,
    /// and the arrow towards the pane, move the focus to the pane.
    fn follow_focus_key(&mut self, key: &KeyEvent) -> bool {
        if self.follow.as_ref().is_none_or(|f| f.focused) || self.tool_window().is_some() {
            return false;
        }
        let ctx = self.files_context();
        // the pane names it as its close key: it is not hdir's while a log is
        // beside the files
        if follow_view::closes_from_files(&self.settings.keymap, ctx, Context::Follow, key) {
            self.close_follow();
            self.closed_from_files(key);
            return true;
        }
        let towards = self.towards_side(ctx, key);
        if towards && let Some(f) = self.follow.as_mut() {
            f.focused = true;
        }
        towards
    }

    /// The table of the active panel's keys.
    fn files_context(&self) -> Context {
        if self.trash_views[self.active].is_some() {
            Context::Trash
        } else {
            Context::Panel
        }
    }

    /// Does `key` go from the files to what stands beside them?
    fn towards_side(&self, ctx: Context, key: &KeyEvent) -> bool {
        match self.settings.keymap.lookup(ctx, key) {
            Some(Action::SwitchPanel) => true,
            Some(Action::FocusRight) => self.active == 0,
            Some(Action::FocusLeft) => self.active == 1,
            _ => false,
        }
    }

    /// `key` closed the pane beside the files: held, it must not go on to
    /// quit hdir.
    fn closed_from_files(&mut self, key: &KeyEvent) {
        self.held_no = Some(key.code);
        if !self.ask_guard.is_zero() {
            self.side_closer = Some(HeldAnswer {
                code: key.code,
                last: (self.mono)(),
                repeating: false,
            });
        }
    }

    /// The hint of a pane beside the files while they have the keys.
    fn side_hint(&self, inside: Context, to: &str, width: usize) -> String {
        match self.leader_view() {
            Some(ctx @ (Context::Panel | Context::Trash)) if self.leader.is_none() => {
                follow_view::hint_from_files(&self.settings.keymap, ctx, inside, to, width)
            }
            // an input line or a question has the keys: `q` is its own
            _ => String::new(),
        }
    }

    fn handle_follow_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.follow.as_mut() else {
            return;
        };
        match pane.key(key, &self.settings.keymap) {
            follow_view::Outcome::Close => self.close_follow(),
            follow_view::Outcome::Unfocus => {
                pane.focused = false;
                pane.full = false;
            }
            follow_view::Outcome::None => {}
        }
    }

    /// Alt+B: measure the active panel's folder in a window over the panels,
    /// or close it.
    fn toggle_du(&mut self) {
        self.window_jump = None;
        if self.du.take().is_some() {
            return;
        }
        let why = if self.active_panel().location.is_archive() {
            Some(crate::i18n::t(
                "압축 파일 안에서는 용량을 분석할 수 없음",
                "Cannot measure the inside of an archive",
            ))
        } else if self.trash_views[self.active].is_some() {
            Some(crate::i18n::t(
                "휴지통에서는 용량을 분석할 수 없음",
                "Cannot measure the trash view",
            ))
        } else {
            None
        };
        if let Some(why) = why {
            self.status = Some(why.into());
            return;
        }
        self.status = None;
        self.follow = None;
        self.monitor = None;
        self.docker = None;
        self.services = None;
        self.packages = None;
        self.close_cron();
        self.git = None;
        let cwd = self.active_panel().cwd.clone();
        // a remote panel: the same pane, counted by `du` on the server
        let mut pane = match self.active_panel().location.session().cloned() {
            Some(session) => DuPane::open_remote(session, cwd),
            None => DuPane::open(cwd, self.props.count_threads.clone()),
        };
        pane.full = self.tool_sizes.full(crate::toolwin::Kind::DiskUsage);
        self.du = Some(pane);
    }

    /// A job or an undo changed the disk: the open pane counts again.
    fn du_changed(&mut self) {
        if let Some(du) = self.du.as_mut() {
            du.refresh();
        }
    }

    /// The active panel goes to `path` on the server of `session`: its
    /// folder, with the cursor on it. Only when the panel is on that server.
    fn go_remote_found(&mut self, session: &Arc<RemoteSession>, path: &Path) {
        let idx = self.active;
        let same = self.panels[idx].location.session().is_some_and(|s| {
            s.target.host == session.target.host && s.target.port == session.target.port
        });
        if !same {
            self.status = Some(
                crate::i18n::t(
                    "이 패널은 그 서버에 있지 않음",
                    "This panel is not on that server",
                )
                .into(),
            );
            return;
        }
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            self.status = None;
            let id = self.next_id();
            let req = self.panels[idx].begin_change_dir(
                id,
                dir.to_path_buf(),
                Some(name.to_os_string()),
                LoadKind::Enter,
            );
            self.dispatch(idx, req);
            self.report_missing = Some(idx);
        }
    }

    fn handle_du_key(&mut self, key: KeyEvent) {
        let Some(pane) = self.du.as_mut() else {
            return;
        };
        let out = pane.key(key, &self.settings.keymap);
        let asks = matches!(out, du_view::Outcome::Delete(_));
        match out {
            du_view::Outcome::Close => {
                self.du = None;
                self.window_jump = None;
            }
            du_view::Outcome::Jump(path) => {
                let session = pane.session().cloned();
                let idx = self.active;
                let loading = |app: &App| app.panels[idx].loading.as_ref().map(|r| r.id);
                let before = loading(self);
                match session {
                    // the panel is local: `go_to_found` would take it off the server
                    Some(session) => self.go_remote_found(&session, &path),
                    None => self.go_to_found(&path),
                }
                // nothing started: refused, and the status says why
                self.window_jump = loading(self)
                    .filter(|id| Some(*id) != before)
                    .map(|id| (crate::toolwin::Kind::DiskUsage, id));
            }
            du_view::Outcome::Delete(path) => match pane.session().cloned() {
                // a server has no trash: the same question as F8 in its panel
                Some(session) => {
                    let name = path.file_name().map(OsString::from);
                    let cwd = path.parent().map(PathBuf::from);
                    if let (Some(name), Some(cwd)) = (name, cwd) {
                        self.ask_remote_delete(session, cwd, vec![name]);
                    }
                }
                None => self.ask_trash(vec![path.clone()], &[path.into_os_string()]),
            },
            du_view::Outcome::None => {}
        }
        if asks && matches!(key.code, KeyCode::Char(_)) {
            self.guard_new_question(key.code);
        }
    }

    /// Run the queued edit: `suspend` leaves the TUI, calls the closure (which
    /// runs the editor) and re-enters; then the panels reload with the cursor
    /// kept on the edited file.
    pub fn run_edit(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.edit_work();
        self.run_here(work, suspend);
    }

    fn edit_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let (job, remote) = if let Some(job) = self.pending_edit.take() {
            if let Some(dir) = self.git_write.editing.take() {
                return Some(self.commit_editor_work(dir, job.argv));
            }
            (job, None)
        } else {
            let w = self.waiting_edit.take()?;
            (w.job, Some(w.ctx))
        };
        if std::mem::take(&mut self.server_ui.editing) {
            // (after the editor: the list is read as it was saved)
            self.server_ui.reread = true;
        }
        let from = self.panels[job.panel].cwd.clone();
        let name = job.name.to_string_lossy();
        let title = crate::tr!("편집: {name}", "Edit: {name}");
        let work = Work::new(
            (job, remote),
            |(job, remote), hands| {
                if remote.is_some() {
                    hands.discard();
                }
                (hands.editor)(&job.argv)
            },
            move |app, (job, remote), came, left| {
                app.edited(job, remote, &from, left.map(|()| or_not_run(came)));
            },
        );
        Some(work.titled(title))
    }

    /// The editor is done; `from` is the folder the panel showed then.
    fn edited(
        &mut self,
        job: EditJob,
        remote: Option<RemoteEditCtx>,
        from: &Path,
        outcome: std::io::Result<EditResult>,
    ) {
        if crate::platform::same_dir(&self.panels[1 - job.panel].cwd, from)
            || self.panels[1 - job.panel].is_list()
        {
            self.reload_after_op(1 - job.panel, None);
        }
        let name = job.name.to_string_lossy().into_owned();
        if let Ok(Err(e)) = &outcome
            && crate::editor::did_not_start(e)
        {
            self.tell_item_failure(
                crate::i18n::t("편집기 실행 실패", "Editor not started"),
                &name,
                e,
            );
        }
        if let Some(path) = self.viewer.as_ref().map(|v| v.path.clone()) {
            self.start_viewer_load(path); // show what the editor saved
        }
        self.reload_git();
        // a late editor: the panel may have moved on since the key, and a
        // file of the same name elsewhere is not the one that was edited
        let still_there = crate::platform::same_dir(&self.panels[job.panel].cwd, from);
        let listed = job.listed && still_there;
        let focus = remote.as_ref().map_or(listed, |ctx| {
            let p = &self.panels[job.panel];
            p.location
                .session()
                .is_some_and(|s| s.name == ctx.session.name)
                && ctx.remote.parent() == Some(p.cwd.as_path())
        });
        // (a server's file is not an entry to stand on)
        let server = self.server_ui.reread;
        self.reload_after_op(job.panel, (focus && !server).then_some(job.name));
        if std::mem::take(&mut self.server_ui.reread) {
            self.read_hosts_anew();
        }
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
        let mut failures = Vec::new();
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
                            "업로드 실패: {}: {}\n  편집한 복사본: {}\n  원격 대상: {}:{}",
                            "Upload failed: {}: {}\n  Edited copy: {}\n  Remote target: {}:{}",
                            crate::search_view::clean(&name),
                            crate::search_view::clean(e),
                            crate::search_view::clean(&k.display().to_string()),
                            crate::search_view::clean(&session.target.host),
                            crate::search_view::clean(&remote.display().to_string())
                        ));
                    }
                    let mut details = vec![e.clone()];
                    if let Some(k) = &d.kept {
                        details.push(crate::tr!(
                            "편집한 복사본: {}",
                            "Edited copy: {}",
                            k.display()
                        ));
                    }
                    details.push(crate::tr!(
                        "원격 대상: {}:{}",
                        "Remote target: {}:{}",
                        session.target.host,
                        remote.display()
                    ));
                    let mut failure = Failure::new(
                        crate::i18n::t("업로드 실패", "Upload failed"),
                        name.clone(),
                        details,
                    );
                    // the kept copy is named again at exit
                    failure.items = vec![name.clone()];
                    failure.said_at_exit = d.kept.is_some();
                    failure.server = Some(session.name.clone());
                    failures.push(failure);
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
        for failure in failures {
            self.tell_failure(failure);
        }
        changed
    }

    /// Wait (bounded) for uploads still running when the app quits. Every
    /// edit that did not reach the server (failed earlier, failed now, or
    /// still running when the wait expires) keeps its local copy; the report
    /// names the copy and the remote destination so the caller can print them
    /// once the terminal is restored.
    ///
    /// `until` is asked all along: a time it gives that is sooner counts.
    pub fn finish_uploads(
        &mut self,
        timeout: Duration,
        until: &mut dyn FnMut() -> Option<Instant>,
    ) -> UploadReport {
        let mut deadline = Instant::now() + timeout;
        while self.has_uploads() {
            deadline = until().map_or(deadline, |by| deadline.min(by));
            if Instant::now() >= deadline {
                break;
            }
            self.tick_uploads();
            std::thread::sleep(Duration::from_millis(20));
        }
        // what has arrived since is not unfinished, and its copy is gone
        self.tick_uploads();
        let mut notes = std::mem::take(&mut self.failed_copies);
        let mut left = Vec::new();
        for u in &self.uploads {
            if !u.abandon.swap(true, Ordering::SeqCst) {
                left.push(fail_glue::unfinished_upload(
                    &u.name, &u.session, &u.remote, &u.local,
                ));
            }
            notes.push(crate::tr!(
                "업로드가 끝나지 않음: {}\n  편집한 복사본: {}\n  원격 대상: {}:{}",
                "Upload not finished: {}\n  Edited copy: {}\n  Remote target: {}:{}",
                crate::search_view::clean(&u.name),
                crate::search_view::clean(&u.local.display().to_string()),
                crate::search_view::clean(&u.session.target.host),
                crate::search_view::clean(&u.remote.display().to_string())
            ));
        }
        for failure in &left {
            self.record_failure(failure);
        }
        UploadReport {
            failed: !notes.is_empty(),
            notes,
        }
    }

    /// Tests: an upload that is done after `time`.
    #[cfg(test)]
    pub(crate) fn upload_that_ends_after(&mut self, time: Duration) {
        let (tx, rx) = mpsc::channel::<UploadDone>();
        std::thread::spawn(move || {
            std::thread::sleep(time);
            let _ = tx.send(UploadDone {
                result: Ok(()),
                unchanged: false,
                kept: None,
            });
        });
        self.uploads.push(Upload {
            rx,
            name: "a b.txt".into(),
            session: crate::testutil::session(crate::testutil::FakeCmd::new(|_| {
                crate::testutil::fail(1, "")
            })),
            remote: PathBuf::from("/srv/a b.txt"),
            local: PathBuf::from("a b.txt"),
            abandon: Arc::new(AtomicBool::new(false)),
            edited: true,
            editor_status: String::new(),
        });
    }

    /// The quit path of `main`: wait for uploads, print the report to `err`
    /// (call after the terminal is restored); `false` means an edit was not
    /// uploaded and the process should exit non-zero.
    pub fn quit_uploads(
        &mut self,
        timeout: Duration,
        until: &mut dyn FnMut() -> Option<Instant>,
        err: &mut dyn std::io::Write,
    ) -> bool {
        // ended by force: what hangs does not keep hdir alive
        let timeout = if self.quit_block.forced() {
            timeout.min(FORCED_UPLOAD_WAIT)
        } else {
            timeout
        };
        if self.has_uploads() {
            let secs = timeout.as_millis().div_ceil(1000);
            let _ = writeln!(
                err,
                "hdir: {}",
                crate::tr!(
                    "수정한 원격 파일의 업로드를 기다리는 중 (최대 {secs}초)…",
                    "waiting up to {secs} s for edited remote files to upload…"
                )
            );
        }
        let report = self.finish_uploads(timeout, until);
        for note in &report.notes {
            // a note is several lines of our own: each is made safe, so the
            // layout stays and no name can bring a control character
            let mut lines = note.split('\n');
            let first = lines.next().unwrap_or_default();
            let _ = writeln!(err, "hdir: {}", crate::compare_view::sanitize(first));
            for line in lines {
                let _ = writeln!(err, "{}", crate::compare_view::sanitize(line));
            }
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
        (!is_dir).then(|| panel.entry_path(e))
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
            let _ = tx.send((
                archive_entry_preview(&sess, &inner, &name, &loader, max, &never),
                0,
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

    /// The viewer opened at `line` (a search hit), `query` what `n` finds.
    /// `expect` is the text the line held when found (the file may have
    /// changed since). A line past what the viewer reads at once is read
    /// as a window around it.
    fn view_path_at(
        &mut self,
        path: PathBuf,
        line: usize,
        query: Option<String>,
        expect: Option<String>,
    ) {
        self.status = None;
        self.viewer_session = None;
        self.viewer_readonly = false;
        self.viewer = Some(Viewer::loading_at(path.clone(), line, query).expecting(expect));
        let (tx, rx) = mpsc::channel();
        let loader = Arc::clone(&self.viewer_loader);
        std::thread::spawn(move || {
            let whole = loader(&path);
            let short =
                matches!(&whole, Preview::Text { lines, truncated: true } if lines.len() < line);
            let got = match short {
                false => (whole, 0),
                true => match crate::search_view::read_view_window(&path, line) {
                    Ok(w) => (
                        Preview::Text {
                            lines: w.lines,
                            truncated: true,
                        },
                        w.first - 1,
                    ),
                    Err(_) => (whole, 0),
                },
            };
            let _ = tx.send(got);
        });
        self.viewer_load = Some(ViewerLoad { rx });
    }

    /// F3 on a remote file: read its head over ssh.
    fn view_remote(&mut self, session: Arc<RemoteSession>, path: PathBuf) {
        self.status = None;
        self.viewer_readonly = false;
        self.viewer_session = Some(session);
        self.viewer = Some(Viewer::loading(path.clone()));
        self.start_viewer_load(path);
    }

    /// The viewer on a server's file at `line` (a line found there): its
    /// head as F3 reads it, or past that, the lines around `line`
    /// ([`crate::grep_remote::window_cmd`]).
    fn view_remote_at(
        &mut self,
        session: Arc<RemoteSession>,
        path: PathBuf,
        line: usize,
        query: Option<String>,
        expect: Option<String>,
    ) {
        self.status = None;
        self.viewer_readonly = false;
        self.viewer_session = Some(Arc::clone(&session));
        self.viewer = Some(Viewer::loading_at(path.clone(), line, query).expecting(expect));
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let head = remote_ops::preview(&session, &path, preview::Limits::VIEWER);
            let short =
                matches!(&head, Preview::Text { lines, truncated: true } if lines.len() < line);
            let got = if short {
                let bytes = crate::platform::remote_bytes(path.as_os_str());
                let (cmd, first) = crate::grep_remote::window_cmd(&bytes, line);
                match session.exec(&cmd) {
                    Ok(out) if out.code == Some(0) && !out.stdout.is_empty() => (
                        Preview::Text {
                            lines: crate::grep_remote::window_lines(&out.stdout),
                            truncated: true,
                        },
                        first - 1,
                    ),
                    _ => (head, 0),
                }
            } else {
                (head, 0)
            };
            let _ = tx.send(got);
        });
        self.viewer_load = Some(ViewerLoad { rx });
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
            let _ = tx.send((preview, 0));
        });
        self.viewer_load = Some(ViewerLoad { rx });
    }

    fn close_viewer(&mut self) {
        self.viewer = None;
        self.viewer_readonly = false;
        self.viewer_session = None;
        self.viewer_load = None; // abandon: the worker's send just fails
        // the viewer may have downloaded what the preview left unread
        self.reread_local_note();
    }

    /// Read again when the preview says its content is not downloaded: it may
    /// be here now, with the size and time it had.
    fn reread_local_note(&mut self) {
        if matches!(&self.preview.shown, Some((t, p)) if t.session.is_none() && is_away_note(p)) {
            self.preview_refresh();
        }
    }

    /// Apply a finished viewer load; returns true when the screen changed.
    fn tick_viewer_load(&mut self) -> bool {
        let Some(load) = self.viewer_load.as_ref() else {
            return false;
        };
        let (preview, skipped) = match load.rx.try_recv() {
            Ok(got) => got,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => (
                Preview::Error(crate::i18n::t("읽기 중단됨", "Read aborted").into()),
                0,
            ),
        };
        self.viewer_load = None;
        match self.viewer.as_mut() {
            Some(v) => {
                v.set_preview_at(preview, skipped);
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
        if let Err(why) = crate::platform::plain_only(&path) {
            self.status = Some(why);
            return false;
        }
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
        if let Err(why) = crate::platform::plain_only(&path) {
            self.status = Some(why);
            return false;
        }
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
            let failures = Arc::clone(&self.launch_failures);
            let spawned = std::thread::Builder::new()
                .name("hdir-spawn".into())
                .spawn(move || {
                    let started = plan.prepare().and_then(|(argv, script)| {
                        let (tx, label, left) = (tx.clone(), err_label.clone(), script.clone());
                        let failures = Arc::clone(&failures);
                        let on_exit = move |code: Option<i32>| {
                            assoc::remove_script(left);
                            // a background program has no screen to say it on
                            let why = code.and_then(|c| {
                                assoc::guard_msg(c).map(str::to_string).or_else(|| {
                                    launcher::shell_could_not_start(c)
                                        .then(|| crate::tr!("종료 코드 {c}", "Exit code {c}"))
                                })
                            });
                            if let Some(e) = why {
                                fail_glue::note_not_started(&failures, &label, &e);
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
                        Err(e) => {
                            fail_glue::note_not_started(&failures, &err_label, &e);
                            crate::tr!("오류: {err_label}: {e}", "Error: {err_label}: {e}")
                        }
                    };
                    let _ = tx.send(msg);
                });
            if let Err(e) = spawned {
                self.tell_not_started(&label, &e.to_string());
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
            key: self
                .active_panel()
                .key_of(path)
                .unwrap_or_else(|| name.clone()),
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
        items.push(system_choice());
        choices.push(OpenChoice::System);
        items.push(self.viewer_choice());
        choices.push(OpenChoice::Viewer);
        self.menu = Some(OpenMenu {
            menu: Menu::new(choose_program_title(), items, 0),
            kind: MenuKind::OpenWith {
                path,
                choices,
                session: self.active_panel().location.session().cloned(),
            },
        });
    }

    pub fn has_pending_run(&self) -> bool {
        let queued = self.pending_run.is_some()
            || self.pending_update.is_some()
            || self.pending_packages.is_some();
        (queued && self.terminal_free()) || self.run_is_late()
    }

    /// [`edit_is_late`](Self::edit_is_late) for the program on a downloaded
    /// copy.
    pub fn run_is_late(&self) -> bool {
        self.pending_run.is_none()
            && self.waiting_run.is_some()
            && self.terminal_free()
            && self.windows_in_the_way() == 0
    }

    /// Run the queued association program: `suspend` leaves the TUI, calls the
    /// closure (which runs the program, and for `wait` rules reads a key) and
    /// re-enters; then the panels showing that directory reload.
    pub fn run_pending(
        &mut self,
        suspend: impl FnOnce(&mut dyn FnMut() -> EditResult) -> std::io::Result<EditResult>,
    ) {
        let work = self.run_work();
        self.run_here(work, suspend);
    }

    fn run_work(&mut self) -> Option<Work> {
        self.fail_box.hide();
        let late = self.run_is_late();
        let (job, fetched) = if let Some(job) = self.pending_run.take() {
            (job, false)
        } else if let Some((_, job)) = self.waiting_run.take_if(|_| late) {
            (job, true)
        } else if self.pending_packages.is_some() {
            return self.packages_work();
        } else {
            return self.update_work();
        };
        let title = format!("{}: {}", job.label, job.name.to_string_lossy());
        let work = Work::new(
            job,
            move |job, hands| {
                if fetched {
                    hands.discard();
                }
                let launcher = &hands.launcher;
                // nothing ran: no output to wait for
                let (argv, script) = match job.plan.clone().prepare() {
                    Ok(a) => a,
                    Err(e) => return (Err(e.clone()), Some(e)),
                };
                let mut not_started = None;
                let r = launcher.run(&argv, &job.cwd).map_err(|e| {
                    let never_ran = launcher::did_not_start(&e);
                    let guard = crate::launcher::exit_code_of(&e).and_then(assoc::guard_msg);
                    let said = guard.map_or(e, str::to_string);
                    if never_ran {
                        not_started = Some(said.clone());
                    }
                    said
                });
                assoc::remove_script(script);
                if job.mode == RunMode::Wait {
                    launcher.wait_key();
                }
                (r, not_started)
            },
            |app, job, came, left| {
                let (result, not_started) = came.unzip();
                let outcome = left.map(|()| or_not_run(result));
                app.program_ran(&job, not_started.flatten(), outcome);
            },
        );
        Some(work.titled(title))
    }

    /// The program is done; `not_started`: why it did not even begin.
    fn program_ran(
        &mut self,
        job: &RunJob,
        not_started: Option<String>,
        outcome: std::io::Result<EditResult>,
    ) {
        for i in 0..2 {
            // a list holds files of many folders: the program may have
            // changed any of them
            if crate::platform::same_dir(&self.panels[i].cwd, &job.cwd) || self.panels[i].is_list()
            {
                let focus = (i == job.panel).then(|| job.key.clone());
                self.reload_after_op(i, focus);
            }
        }
        self.reload_git();
        let name = job.name.to_string_lossy();
        if let Some(why) = not_started {
            self.tell_not_started(&job.label, &why);
        }
        self.status = Some(match outcome {
            Ok(Ok(())) => crate::tr!("실행 완료: {name}", "Finished: {name}"),
            Ok(Err(e)) => crate::tr!("오류: {}: {e}", "Error: {}: {e}", job.label),
            Err(e) => crate::tr!("터미널 복귀 실패: {e}", "Terminal restore failed: {e}"),
        });
    }

    /// F1 inside the viewer: help for the viewer keys only.
    fn open_viewer_help(&mut self) {
        self.open_help_box(Page::ViewerHelp);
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
            if !self.open_leader(&key, Context::Viewer) {
                self.hint_unbound(&key, Context::Viewer);
            }
            return;
        };
        self.viewer_action(action);
    }

    /// An action of the viewer's keymap (a key, or the leader menu).
    fn viewer_action(&mut self, action: Action) {
        let Some(v) = self.viewer.as_mut() else {
            return;
        };
        match action {
            Action::Edit if self.viewer_readonly => self.status = Some(archive_read_only()),
            Action::Edit if self.viewer_session.is_some() => {
                let path = v.path.clone();
                if let Some(session) = self.viewer_session.clone() {
                    self.start_remote_fetch(session, path, FetchPurpose::ViewerEdit);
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
        if names.is_empty() || self.refuse_unread(&names) {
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
        let mut sources: Vec<PathBuf> = names
            .iter()
            .map(|n| self.active_panel().path_of(n))
            .collect();
        let mut names = names;
        if self.active_panel().is_list() {
            // files of many folders land in one: only a plain local folder
            // takes them, a folder and what is in it go once, and two files
            // of one name would land on each other
            if !matches!(self.other_panel().location, Location::Local) {
                self.status = Some(
                    crate::i18n::t(
                        "찾기 목록은 로컬 폴더로만 복사·이동할 수 있음",
                        "A found-files list can only be copied or moved to a local folder",
                    )
                    .into(),
                );
                return;
            }
            sources = crate::feed::drop_nested(sources);
            if let Some(name) = crate::feed::same_name_clash(&sources) {
                let name = crate::search_view::clean(&name.to_string_lossy());
                self.status = Some(crate::tr!(
                    "이름이 같은 항목이 둘 이상이라 한 폴더로 보낼 수 없음: {name} (하나씩 보내세요)",
                    "Two items are named {name} and would land on each other: send them one at a time"
                ));
                return;
            }
            // the prompt names the files, not their paths
            names = sources
                .iter()
                .filter_map(|p| p.file_name().map(OsString::from))
                .collect();
        }
        let title = match kind {
            JobKind::Copy => crate::i18n::t("복사", "Copy"),
            JobKind::Move => crate::i18n::t("이동", "Move"),
            JobKind::Delete => crate::i18n::t("영구 삭제", "Delete"),
        };
        let initial = crate::platform::shown(&self.other_panel().cwd);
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
        // the input line shows the end of a long path: with the other panel
        // out of sight, the question names the folder whole
        let prompt = if self.other_panel_hidden() {
            let target = crate::search_view::escaped(&initial);
            format!("{} ({target}):", prompt.trim_end_matches(':'))
        } else {
            prompt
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
        let list = list_id;
        PanelsAt {
            active: self.active,
            at: [one(&self.panels[0]), one(&self.panels[1])],
            lists: [list(&self.panels[0]), list(&self.panels[1])],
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
            // the local side goes through tar and ssh, which read plain paths
            let mut local: Vec<&Path> = Vec::new();
            if matches!(src_loc, Location::Local) {
                local.extend(sources.iter().map(PathBuf::as_path));
            }
            let other_cwd = self.other_panel().cwd.clone();
            let typed =
                (matches!(dst_loc, Location::Local)).then(|| resolve_dest(input, &other_cwd));
            local.extend(typed.as_deref());
            if let Some(why) = local
                .into_iter()
                .find_map(|p| crate::platform::plain_only(p).err())
            {
                self.status = Some(why);
                return;
            }
            // With a remote side the destination is on the other panel's
            // host, so a relative path starts from the other panel.
            let other = &self.other_panel().cwd;
            let dest_dir = match dst_loc {
                Location::Local | Location::Archive(_) | Location::List(_) => {
                    resolve_dest(input, other)
                }
                Location::Remote(_) => other.join(input),
            };
            let local_source = !src_loc.is_remote();
            let side = |l: Location| match l {
                Location::Local | Location::Archive(_) | Location::List(_) => transfer::Side::Local,
                Location::Remote(s) => transfer::Side::Remote(s),
            };
            let to = crate::platform::shown(&dest_dir);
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
                rsync: self.settings.rsync.clone(),
            };
            // a remote source cannot be looked at without asking the host
            let expect = if local_source {
                self.expected_kinds(&sources)
            } else {
                Vec::new()
            };
            (What::Transfer { spec, expect }, to)
        } else {
            let dest = resolve_dest(input, &self.active_panel().cwd);
            // a path that cannot be spelled exactly never reaches a writer
            if let Some(why) = std::iter::once(&dest)
                .chain(sources.iter())
                .find_map(|p| crate::platform::misread(p).err())
            {
                self.status = Some(why);
                return;
            }
            let spec = JobSpec {
                kind,
                sources: sources.clone(),
                dest_dir: crate::platform::dest_for(&sources, dest),
            };
            let to = crate::platform::shown(&spec.dest_dir);
            let expect = self.expected_kinds(&sources);
            (What::Local { spec, expect }, to)
        };
        let tkind = match kind {
            JobKind::Copy => tasks::Kind::Copy,
            JobKind::Move => tasks::Kind::Move,
            // not a transfer: a delete is put in the line by its own question
            JobKind::Delete => tasks::Kind::Purge,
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
        if panel.is_list() {
            // entries of many folders: told apart by their whole path
            let mut by_path: HashMap<PathBuf, &crate::panel::Entry> =
                HashMap::with_capacity(listing.len());
            for e in listing {
                by_path.entry(panel.entry_path(e)).or_insert(e);
            }
            return sources
                .iter()
                .filter_map(|p| Some((p, *by_path.get(p)?)))
                .collect();
        }
        let mut by_name: HashMap<&OsStr, &crate::panel::Entry> =
            HashMap::with_capacity(listing.len());
        for e in listing {
            by_name.entry(e.os_name.as_os_str()).or_insert(e);
        }
        sources
            .iter()
            .filter(|p| crate::platform::is_in(p, &panel.cwd))
            .filter_map(|p| Some((p, *by_name.get(p.file_name()?)?)))
            .collect()
    }

    /// Whether a list's rows among `names` are not read yet: then there is
    /// no kind, size or time to check a job against when it starts, so the
    /// job is not made now; says so.
    fn refuse_unread(&mut self, names: &[OsString]) -> bool {
        let panel = self.active_panel();
        let wanted: std::collections::HashSet<&OsStr> =
            names.iter().map(OsString::as_os_str).collect();
        let unread = panel.is_list()
            && panel
                .entries
                .iter()
                .any(|e| e.extra.no_size && wanted.contains(e.os_name.as_os_str()));
        if unread {
            self.status = Some(
                crate::i18n::t(
                    "목록을 읽는 중, 잠시 뒤 다시",
                    "Still reading the list, try again in a moment",
                )
                .into(),
            );
        }
        unread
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
    fn queue_trash(&mut self, paths: Vec<PathBuf>, asked: &[JobId]) {
        let expect = self.expected_stamps(&paths);
        let from = sources_label(&paths);
        let to = crate::i18n::t("휴지통", "Trash").to_string();
        let blockers = self.queue.blockers(asked);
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

    /// The question for a delete of `paths` when finished jobs that did not
    /// end cleanly on them are still listed, and those jobs: saying yes to
    /// it is about every one of them.
    /// `on`: the server the paths are on (`None`: this computer). A job
    /// counts when it ran there, under this name or one that leads there.
    fn earlier_problem(
        &self,
        paths: &[PathBuf],
        on: Option<&RemoteSession>,
    ) -> Option<(Vec<JobId>, Vec<String>)> {
        let jobs = match on {
            None => self.queue.finished_problems_on(paths, None),
            Some(s) => {
                let machine = |dest: &str, port| servers::machine(dest, port, &self.ssh_hosts);
                let here = machine(&s.target.host, s.target.port);
                self.queue.finished_problems_where(paths, |m| {
                    m.host.as_deref() == Some(&s.name)
                        || m.at.as_ref().is_some_and(|(h, p)| machine(h, *p) == here)
                })
            }
        };
        let (j, rest) = jobs.split_first()?;
        let why = j.note.clone().unwrap_or_default();
        let mut msg = vec![
            crate::tr!(
                "작업 #{}({} {})이 끝나지 않았음:",
                "Job #{} ({} {}) did not finish:",
                j.id,
                j.meta.kind.label(),
                ui::tail_width(&j.meta.from, 30)
            ),
            why.chars().take(120).collect(),
        ];
        // the first few by name, so the question stays on screen
        const NAMED: usize = 3;
        msg.extend(rest.iter().take(NAMED - 1).map(|j| {
            crate::tr!(
                "작업 #{}({} {})도 끝나지 않았음",
                "Job #{} ({} {}) did not finish either",
                j.id,
                j.meta.kind.label(),
                ui::tail_width(&j.meta.from, 30)
            )
        }));
        if jobs.len() > NAMED {
            msg.push(crate::tr!("외 {}개", "and {} more", jobs.len() - NAMED));
        }
        msg.push(
            crate::i18n::t(
                "그래도 지우시겠습니까? (원본이 남아 있어야 할 수 있음)",
                "Delete anyway? (the original may be all that is left)",
            )
            .to_string(),
        );
        Some((jobs.iter().map(|j| j.id).collect(), msg))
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

    /// The red question before `names` go for good on `server`. `earlier` is
    /// what [`App::earlier_problem`] said, for the second question; it joins
    /// the first line, the only one that wraps instead of being cut.
    fn remote_delete_dialog(server: &str, names: &[OsString], earlier: &[String]) -> Dialog {
        let mut msg = vec![permanent_head(names.len())];
        for line in earlier {
            msg[0].push(' ');
            msg[0].push_str(line);
        }
        msg.extend(
            names
                .iter()
                .take(5)
                .map(|n| n.to_string_lossy().into_owned()),
        );
        if names.len() > 5 {
            msg.push(crate::tr!("외 {}개", "and {} more", names.len() - 5));
        }
        Dialog::danger_choice(
            &crate::tr!(
                "영구 삭제 (원격: {})",
                "Permanent delete (remote: {})",
                server
            ),
            msg,
            crate::i18n::t("삭제", "Delete"),
            crate::i18n::t("취소", "Cancel"),
        )
        .reflow()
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
    fn enqueue(&mut self, mut plan: Plan) -> Option<JobId> {
        if self.queue.is_full() {
            self.status = Some(self.line_full());
            return None;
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
        // what the delete's worker is stopped by is read from the job
        match &plan.what {
            What::Trash { blockers, .. } | What::Cleanup { blockers, .. } => {
                plan.meta.stopped_by = blockers.stopped_by.clone();
            }
            What::Purge(spec) => plan.meta.stopped_by = spec.blockers.stopped_by.clone(),
            _ => {}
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
                self.jobs_keys()
            ));
        }
        Some(e.id)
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
        let list = p.is_list();
        let mut names: Vec<OsString> = paths
            .iter()
            .filter_map(|q| crate::panel::selection_key(list, &at.1, q))
            .filter(|k| p.selected.remove(k))
            .collect();
        if list {
            // what lies inside a folder that is sent goes with it: out of the
            // selection too, and back with the rest if the job fails
            let inside = crate::feed::selected_inside(&p.selected, &at.1, paths);
            for k in inside {
                p.selected.remove(&k);
                names.push(k);
            }
        }
        (!names.is_empty()).then(|| tasks::SelectionBack {
            panel,
            server: at.0,
            cwd: at.1.clone(),
            list: list_id(p),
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
        restore_selection(&mut self.panels[sel.panel], sel, done);
    }

    /// The question of the running job waits for the user: say how to open it.
    fn ask_notice(&self) -> Option<String> {
        use unicode_width::UnicodeWidthStr;
        let job = self.job.as_ref()?;
        let id = job.id;
        let ga = crate::i18n::subject_particle(id);
        let (question, short) = if self.pending_conflict.is_some() {
            (
                crate::tr!(
                    "작업 #{id}{ga} 덮어쓸지 묻고 있음",
                    "Job #{id} asks whether to overwrite"
                ),
                crate::tr!("#{id} 덮어쓰기?", "#{id} overwrite?"),
            )
        } else if self.pending_large.is_some() {
            (
                crate::tr!(
                    "작업 #{id}{ga} 큰 압축을 풀지 묻고 있음",
                    "Job #{id} asks whether to extract a large archive"
                ),
                crate::tr!("#{id} 압축 풀기?", "#{id} extract?"),
            )
        } else {
            return None;
        };
        // a narrow screen shortens the question, never the keys
        let keys = self.answer_keys();
        let room = usize::from(self.term_width).saturating_sub(1);
        let fits = |s: &String| self.term_width == 0 || s.width() <= room;
        Some(
            [question, short]
                .into_iter()
                .map(|q| format!("{q}: {keys}"))
                .find(fits)
                .unwrap_or(keys),
        )
    }

    /// What to press, from where the user is, to get at a waiting question:
    /// the leader menu's entry for the job list, or the key bound to it where
    /// the menu has none.
    fn answer_keys(&self) -> String {
        let by_leader = |ctx| self.leader_path_to_jobs(ctx);
        // without a menu entry: the bound key, and the F9 menu beside it
        let bound = || {
            let menu = crate::i18n::t("F9 메뉴", "F9 menu");
            let keys = self
                .settings
                .keymap
                .keys_for(Context::Panel, Action::JobList);
            if keys.is_empty() {
                menu.to_string()
            } else {
                format!("{} · {menu}", self.job_list_keys())
            }
        };
        let panel = || by_leader(Context::Panel).unwrap_or_else(bound);
        let (mut close_first, keys) = if self.job_list.is_some() {
            let row = crate::i18n::t("목록 줄에서 Enter", "Enter on its row");
            (false, row.to_string())
        } else if self.tool_has_the_keys() {
            // it takes the keys to the jobs itself; in a filter `\` is text
            (false, if self.pane_typing() { bound() } else { panel() })
        } else {
            match self.leader_view() {
                Some(ctx @ (Context::Panel | Context::Trash)) => {
                    (false, by_leader(ctx).unwrap_or_else(bound))
                }
                view => match view.and_then(by_leader) {
                    Some(keys) => (false, keys),
                    // something else has the keys: it is closed first
                    None => (true, panel()),
                },
            }
        };
        // the failure window takes every key but the quit ones
        close_first |= self.fail_box_visible();
        if close_first {
            crate::tr!("Esc 후 {keys}", "Esc, then {keys}")
        } else {
            keys
        }
    }

    /// The leader menu's keys to the job list in `ctx`, where it has them.
    fn leader_path_to_jobs(&self, ctx: Context) -> Option<String> {
        self.settings.leader.path_text(ctx, Action::JobList)
    }

    /// The keys to the job list from the panels, for messages: the leader
    /// menu's, or the bound key where the menu has none.
    fn jobs_keys(&self) -> String {
        self.leader_path_to_jobs(Context::Panel)
            .unwrap_or_else(|| self.job_list_keys())
    }

    /// The status line with the waiting-question notice: a fresh message
    /// keeps its place and the notice is appended (the message gives way when
    /// both do not fit); with no message the notice stands alone.
    fn status_with_notice(&self, status: Option<&str>) -> Option<String> {
        use unicode_width::UnicodeWidthStr;
        let Some(notice) = self.ask_notice().or_else(|| self.held_window_notice()) else {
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

    /// The keys that send the search results to the panel, for the hint.
    fn search_feed_keys(&self) -> String {
        let keys: Vec<String> = self
            .settings
            .keymap
            .keys_for(Context::Search, Action::FeedPanel)
            .iter()
            .take(1)
            .map(|k| k.to_string())
            .collect();
        if keys.is_empty() {
            "(Tab)".to_string()
        } else {
            keys.join("/")
        }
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
        while !self.quitting
            && !self.leaving()
            && !self.box_is_alone()
            && self.job.is_none()
            && self.task.is_none()
        {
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
            let names: Vec<String> = failed
                .iter()
                .filter_map(|id| self.queue.get(*id))
                .map(|j| format!("{} → {}", j.meta.from, j.meta.to))
                .collect();
            let keys = self.jobs_keys();
            let mut status = crate::tr!(
                "서버 연결이 끊겨 대기 작업 {}개가 실패함 ({keys})",
                "Connection lost: {} waiting jobs failed ({keys})",
                failed.len()
            );
            if !held.is_empty() {
                status.push_str(&held_note(held.len()));
            }
            self.tell_failure(Failure::new(
                crate::i18n::t("작업 실패", "Operation failed"),
                status.clone(),
                names,
            ));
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
            self.tell_failure(Failure::new(
                crate::i18n::t("작업 실패", "Operation failed"),
                note.clone(),
                Vec::new(),
            ));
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
            finder: finder_glue::FinderWait::new(handle.finder()),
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
                #[cfg(test)]
                let hook = self.copy_hook.clone();
                #[cfg(not(test))]
                let hook = None;
                let h = if expect.is_empty() {
                    JobHandle::spawn_with(spec, hook)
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
            What::Purge(spec) => {
                self.job = Some(running(JobHandle::spawn_delete_with(
                    spec,
                    self.perm_delete_hook.clone(),
                )));
                self.status = Some(crate::i18n::t("영구 삭제 중…", "Deleting permanently…").into());
            }
            What::Cleanup { job, blockers } => {
                let trash = Arc::clone(&self.trash);
                self.task_job = Some(id);
                self.watch_finder(id, Arc::clone(&job.watch));
                self.task = Some(BgTask::spawn(BgKind::Trash, move || {
                    BgResult::Trash(job.run(&*trash, &blockers))
                }));
                self.status =
                    Some(crate::i18n::t("휴지통으로 이동 중…", "Moving to trash…").into());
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
                let watch = Arc::new(trash::Watch::default());
                self.watch_finder(id, Arc::clone(&watch));
                self.task = Some(BgTask::spawn(BgKind::Trash, move || {
                    // links and `..` are resolved here, off the UI thread
                    let stopped = blockers.stops(&paths);
                    let stopped_paths: std::collections::HashSet<&PathBuf> =
                        stopped.iter().map(|(p, _)| p).collect();
                    let live: Vec<PathBuf> = paths
                        .iter()
                        .filter(|p| !stopped_paths.contains(p))
                        .cloned()
                        .collect();
                    let mut done = trash::delete_checked(&*trash, &live, &expect, &watch);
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
        if let Err(why) = crate::platform::misread(&dest_dir) {
            self.status = Some(why);
            return;
        }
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
                    esc_answers_later(),
                ],
                [
                    crate::i18n::t("취소(c)", "Cancel"),
                    crate::i18n::t("계속(g)", "Go on"),
                ]
                .map(String::from)
                .to_vec(),
                0,
            )
            .no_wrap(),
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
        let to = crate::platform::shown(&spec.dest_dir);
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
        if req.kind != LoadKind::Reload {
            self.note_panel_moved(idx);
        }
        self.send_load(idx, req);
    }

    /// [`App::dispatch`] for a request that moves the panel nowhere new.
    fn send_load(&mut self, idx: usize, req: LoadRequest) {
        let hidden = self.panels[idx].show_hidden;
        // Local panels use the loader's default reader; remote ones list over
        // ssh, archives from their entry list. A request may read from
        // another place than the panel is in now (into or out of an archive).
        let from = req
            .location
            .clone()
            .unwrap_or_else(|| self.panels[idx].location.clone());
        let vfs: Option<Arc<dyn crate::vfs::Vfs>> = match &from {
            Location::Local => None,
            // a list reads its own files again, never the searched folder
            Location::List(_) => Some(Arc::new(self.panels[idx].list_vfs())),
            other => Some(other.vfs()),
        };
        self.loader.request_vfs(idx, req.id, req.dir, hidden, vfs);
    }

    /// Start an async reload of panel `idx` (cursor on `focus` if given).
    fn reload_panel(&mut self, idx: usize, focus: Option<OsString>) {
        let id = self.next_id();
        let req = self.panels[idx].begin_reload(id, focus);
        self.dispatch(idx, req);
    }

    /// What identifies the entry under panel `idx`'s cursor for a preview.
    fn cursor_sig(
        &self,
        idx: usize,
    ) -> Option<(OsString, EntryKind, u64, Option<std::time::SystemTime>)> {
        let e = self.panels[idx].current()?;
        Some((e.os_name.clone(), e.kind.clone(), e.size, e.modified))
    }

    /// Reload panel `idx` because its folder changed on disk.
    fn reload_panel_quiet(&mut self, idx: usize) {
        let id = self.next_id();
        let req = self.panels[idx].begin_auto_reload(id);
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
            let quiet = self.panels[idx].loading.as_ref().is_some_and(|r| r.quiet);
            let cursor_before = self.cursor_sig(idx);
            let selected_before = self.panels[idx].selected.len();
            // `cd -` needs a real folder, not a path inside an archive
            let before_real = self.panels[idx].real_cwd();
            let failed = res.result.is_err();
            let still_there = res.still_there;
            if self.panels[idx].finish_load(res) {
                changed = true;
                // it covers the panel it went to: a move that failed leaves
                // it open, with the reason in its footer
                if let Some((kind, _)) = self.window_jump.take_if(|(_, l)| *l == id)
                    && !failed
                {
                    match kind {
                        // the files it went to are in sight beside it
                        crate::toolwin::Kind::Monitor
                            if idx == self.active && self.monitor_beside() =>
                        {
                            self.leave_monitor();
                        }
                        crate::toolwin::Kind::Monitor => self.monitor = None,
                        _ => self.du = None,
                    }
                }
                self.cd_load_ended(idx, id);
                // only a change of real folder counts: going into an archive,
                // around in it and out again is not a trip somewhere else
                if self.panels[idx].real_cwd() != before_real {
                    self.prev_dirs[idx] = Some(before_real);
                }
                if !quiet {
                    self.preview_refresh();
                } else {
                    // a folder watcher's reload: the preview only moves when
                    // the file under the cursor is not the one it showed
                    if idx == self.active && cursor_before != self.cursor_sig(idx) {
                        self.preview_refresh();
                    } else if idx == self.active {
                        self.reread_local_note();
                    }
                    let lost = selected_before.saturating_sub(self.panels[idx].selected.len());
                    // not while hdir's own job runs: those files are its work
                    if lost > 0 && !self.busy() {
                        self.status = Some(crate::tr!(
                            "선택한 항목 {lost}개가 사라짐",
                            "{lost} selected item(s) disappeared"
                        ));
                    }
                }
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
                // (only the load that goto started: another one that replaced it
                // leaves the flag on, the safe side)
                if self.goto_hidden[idx].take_if(|l| *l == id).is_some()
                    && self.panels[idx].error.is_some()
                {
                    self.panels[idx].show_hidden = false;
                }
                let missed = self.panels[idx].focus_missed.take();
                if self.report_missing == Some(idx) {
                    self.report_missing = None;
                    if let Some(note) = missed.and_then(|n| {
                        not_in_list_note(&n.to_string_lossy(), self.panels[idx].error.as_deref())
                    }) {
                        self.status = Some(note);
                    }
                }
                if std::mem::take(&mut self.panels[idx].reload_after_load) {
                    self.reload_panel(idx, None);
                }
                let again = self.asked_again[idx].take_if(|l| *l == id).is_some();
                match kind {
                    _ if !failed => self.settle_left(idx, id),
                    Some(LoadKind::Reload) if !still_there => self.leave_removed(idx),
                    Some(LoadKind::Reload) => {}
                    // the folder that could not be entered says nothing about
                    // the one still shown: look at that one
                    _ if self.panels[idx].loading.is_none() && self.panels[idx].may_be_gone() => {
                        self.reload_panel(idx, None);
                    }
                    _ => {}
                }
                // a move asked again after a reconnect failed: what is shown
                // was read before the connection was lost
                if again && failed && self.panels[idx].loading.is_none() {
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
        let boxes = self.fail_box.rev();
        self.tick_netcheck();
        let loaded = self.drain_loads() | self.tick_connect() | self.tick_fetch();
        let task =
            self.tick_task() | self.tick_viewer_load() | self.tick_probe() | self.tick_uploads();
        let task = task | self.tick_cd() | self.open_waiting_ask() | self.note_waiting();
        let spawned = self.tick_spawn()
            | self.tick_place()
            | self.start_queued_place()
            | self.tick_pair()
            | self.start_queued_pair()
            | self.tick_tree()
            | self.tick_search()
            | self.tick_jump()
            | self.tick_rename()
            | self.tick_dir_jump()
            | self.tick_restore()
            | self.tick_start_files()
            | self.tick_favorites()
            | self.tick_locations()
            | self.tick_owner()
            | self.tick_servers()
            | self.tick_compare()
            | self.tick_dircmp()
            | self.tick_pack()
            | self.tick_checksum()
            | self.tick_perm()
            | self.tick_perm_reload()
            | self.props.tick()
            | self.tick_watch()
            | self.follow.as_mut().is_some_and(|f| {
                let sessions = self.panels.iter().filter_map(|p| p.location.session());
                f.tick() | f.take_session(sessions)
            })
            | self.du.as_mut().is_some_and(DuPane::tick)
            | self.tick_monitor()
            | self.tick_docker()
            | self.tick_services()
            | self.tick_packages()
            | self.tick_cron()
            | self.tick_faillog()
            | self.tick_git()
            | self.tick_git_write()
            | self.tick_cleanup()
            | self.tick_update()
            | self.tick_hints()
            | self.tick_shell()
            | self.tick_box()
            | self.tick_complete()
            | self.sync_leader();
        let preview = self.tick_preview() | self.viewer.as_mut().is_some_and(|v| v.tick_md());
        let preview = preview | self.tick_perm_records();
        let splash = self.tick_splash();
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
        self.track_visits();
        self.sync_filter();
        // the Classic clock: redraw once the minute it shows has passed
        let minute = self.mode == Mode::Classic
            && self
                .drawn_minute
                .is_some_and(|m| m != crate::clock::unix_secs((self.clock)()).div_euclid(60));
        let job = self.tick_job();
        let finder = self.tick_finder();
        let window = self.tick_job_window() | finder;
        let asking = self.tick_quit_block() | self.refresh_quit_question();
        let told = self.fail_box.rev() != boxes;
        job || window
            || asking
            || loaded
            || task
            || preview
            || spawned
            || minute
            || asked
            || pumped
            || splash
            || told
    }

    /// Drop the start screen when something else is open: that wins, and the
    /// start screen must not come back when it is closed. True when dropped.
    fn settle_splash(&mut self) -> bool {
        if self.splash.is_some() && !self.calm() {
            self.splash = None;
            return true;
        }
        false
    }

    /// Close the start screen when its time is up; true when it went.
    fn tick_splash(&mut self) -> bool {
        if self.splash.is_none() {
            return false;
        }
        if self.settle_splash() {
            return true;
        }
        let now = (self.clock)();
        if self.splash.as_mut().is_some_and(|s| s.expired(now)) {
            self.splash = None;
            return true;
        }
        false
    }

    /// The local folder panel `idx` shows, when it should be watched: not a
    /// remote or archive location, not the trash view.
    fn watch_target(&self, idx: usize) -> Option<PathBuf> {
        let p = &self.panels[idx];
        (matches!(p.location, Location::Local) && self.trash_views[idx].is_none())
            .then(|| p.cwd.clone())
    }

    /// Something is open that a reload under it would confuse: a question
    /// about files, a form over names, text being typed, a full-screen page.
    fn watch_deferred(&self) -> bool {
        // A job's question nobody has opened does not count: it can wait
        // for hours while the user works in the panels.
        !self.calm() || self.viewer_load.is_some()
    }

    /// Keep the folder watches in line with the panels and reload the
    /// panels whose folders changed on disk (debounced, see [`crate::watch`]).
    fn tick_watch(&mut self) -> bool {
        let on = self.settings.config.auto_refresh.unwrap_or(true);
        let wanted = [self.watch_target(0), self.watch_target(1)];
        self.watch.sync(on, &wanted);
        let mut changed = false;
        if let Some(msg) = self.watch.pump().pop() {
            self.status = Some(msg);
            changed = true;
        }
        if on && !self.watch_deferred() {
            let ready = [
                self.panels[0].loading.is_none(),
                self.panels[1].loading.is_none(),
            ];
            let gap = self.busy().then_some(crate::watch::BUSY_GAP);
            for idx in self.watch.take_due(ready, gap) {
                self.reload_panel_quiet(idx);
                changed = true;
            }
        }
        changed
    }

    /// Show the newest finished background-spawn result.
    fn tick_spawn(&mut self) -> bool {
        let mut changed = false;
        while let Ok((bytes, n)) = self.clip_osc_rx.try_recv() {
            self.osc_out.push_back(bytes);
            self.status = Some(crate::tr!(
                "{n}개 경로를 터미널로 보냄 (OSC 52)",
                "Sent {n} path(s) to the terminal (OSC 52)"
            ));
            changed = true;
        }
        while let Ok(msg) = self.spawn_rx.try_recv() {
            self.status = Some(msg);
            changed = true;
        }
        changed |= self.take_launch_failures();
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
        let finder = self.end_finder();
        let changes = task.kind.changes_something();
        match (task.kind, result) {
            (BgKind::Trash, Some(BgResult::Trash(tracked))) => {
                self.du_changed();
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
                let asked: Vec<PathBuf> = results.iter().map(|(p, _)| p.clone()).collect();
                self.follow_removed(None, &asked);
                let ok = done.len();
                let first = failed
                    .first()
                    .and_then(|(_, r)| r.as_ref().err())
                    .cloned()
                    .unwrap_or_default();
                let left = failed.iter().filter(|(_, r)| {
                    r.as_ref()
                        .is_err_and(|why| why == trash::finder_cancelled_msg())
                });
                let left = left.count();
                // nothing but what the cancel left (it may have come too
                // late): not a problem to report
                let cancelled = finder.cancelled && left > 0 && left == failed.len();
                let mut status = match failed.len() {
                    0 => crate::tr!("휴지통: {ok}개", "Trash: {ok} items"),
                    n if cancelled => crate::tr!(
                        "휴지통: {ok}개, 취소함 {n}개",
                        "Trash: {ok} items, {n} cancelled"
                    ),
                    _ if ok == 0 => crate::tr!("오류: {first}", "Error: {first}"),
                    n => crate::tr!(
                        "휴지통: {ok}개, 실패 {n}개: {first}",
                        "Trash: {ok} items, {n} failed: {first}"
                    ),
                };
                if lost > 0 {
                    status.push_str(crate::i18n::t(" · 되돌리기 정보 없음", " · no undo info"));
                }
                if left > 0 {
                    status += &finder.box_note;
                }
                if !undo.is_empty() {
                    self.undo.push(UndoOp::Trash { items: undo });
                }
                // quitting: no box is seen, `quit_jobs` prints the lines
                if cancelled && self.running {
                    // (the status says it)
                } else if !self.running && !failed.is_empty() {
                    let n = failed.len();
                    if n == 1 || cancelled {
                        self.quit_problems.push(status.clone());
                    } else {
                        self.quit_problems.push(crate::tr!(
                            "휴지통: {ok}개, 실패 {n}개",
                            "Trash: {ok} items, {n} failed"
                        ));
                        let rows = failed.iter().filter_map(|(p, r)| {
                            let why = r.as_ref().err()?;
                            Some(format!("{}: {why}", p.display()))
                        });
                        self.quit_problems.extend(rows.take(fail_glue::EXIT_ITEMS));
                        let more = n.saturating_sub(fail_glue::EXIT_ITEMS);
                        if more > 0 {
                            self.quit_problems
                                .push(crate::tr!("외 {more}개", "and {more} more"));
                        }
                    }
                } else if !failed.is_empty() {
                    let n = failed.len();
                    let details = failed
                        .iter()
                        .filter_map(|(p, r)| {
                            let why = r.as_ref().err()?;
                            Some(format!("{}: {why}", p.display()))
                        })
                        .collect();
                    self.tell_failure(Failure::new(
                        crate::i18n::t("삭제 실패", "Delete failed"),
                        crate::tr!(
                            "휴지통: {ok}개, 실패 {n}개",
                            "Trash: {ok} items, {n} failed"
                        ),
                        details,
                    ));
                }
                let state = if failed.is_empty() {
                    tasks::State::Done
                } else if cancelled {
                    tasks::State::Cancelled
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
                    self.tell_item_failure(
                        crate::i18n::t("폴더 만들기 실패", "New folder failed"),
                        &name,
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (BgKind::Rename { panel, from, name }, Some(BgResult::Rename(res))) => match res {
                Ok((to, marks)) => {
                    let parent = from.parent().map(PathBuf::from).unwrap_or_default();
                    // a list names its entries by path: the entry takes the
                    // new one (and the cursor follows it), or it would
                    // vanish from the next look at the files
                    let focus: OsString = self.panels[panel]
                        .list_renamed(&from, &to)
                        .unwrap_or_else(|| OsString::from(&name));
                    // (a list beside follows too)
                    let moved = [(from, to)];
                    self.panels[1 - panel].list_moved(&moved);
                    self.follow_favorites(moved.to_vec());
                    let [(from, to)] = moved;
                    self.undo.push(UndoOp::Rename { from, to, marks });
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&focus),
                        crate::tr!("이름 변경: {name}", "Renamed: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.tell_item_failure(
                        crate::i18n::t("이름 변경 실패", "Rename failed"),
                        &format!("{} → {name}", from.display()),
                        &e.to_string(),
                    );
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
                Ok(marks) => {
                    // the selection follows the names
                    let p = &mut self.panels[panel];
                    if crate::platform::same_dir(&p.cwd, &dir) {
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
                    let group = crate::rename::Group { dir, pairs };
                    let paths: Vec<_> = group.paths().collect();
                    self.panels[1 - panel].list_moved(&paths);
                    self.follow_favorites(paths);
                    let crate::rename::Group { dir, pairs } = group;
                    self.undo.push(UndoOp::BatchRename {
                        dir: dir.clone(),
                        pairs,
                        marks,
                    });
                    self.after_fs_op(
                        panel,
                        &dir,
                        focus.as_deref(),
                        crate::tr!("이름 변경: {n}개", "Renamed: {n}"),
                    );
                }
                Err(e) => self.batch_rename_failed(e),
            },
            (
                BgKind::MultiRenameIn {
                    panel,
                    root,
                    groups,
                },
                Some(BgResult::MultiRename(res)),
            ) => match res {
                Ok(marks) => {
                    // the entries (and with them the cursor) take the new
                    // paths, or they would drop out of the list
                    let paths: Vec<_> = groups.iter().flat_map(|g| g.paths()).collect();
                    for p in &mut self.panels {
                        p.list_moved(&paths);
                    }
                    let p = &self.panels[panel];
                    let on = p.current().filter(|_| p.is_list());
                    let focus = on.map(|e| e.os_name.clone());
                    // (the other panel may show one of the folders: it is
                    // read again whatever it shows)
                    let dir = self.panels[1 - panel].cwd.clone();
                    let n = paths.len();
                    self.follow_favorites(paths);
                    self.undo.push(UndoOp::BatchRenameIn {
                        root,
                        groups,
                        marks,
                    });
                    self.after_fs_op(
                        panel,
                        &dir,
                        focus,
                        crate::tr!("이름 변경: {n}개", "Renamed: {n}"),
                    );
                }
                Err(e) => self.batch_rename_failed(e),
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
                    self.tell_item_failure(
                        crate::i18n::t("폴더 만들기 실패", "New folder failed"),
                        &name,
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (
                BgKind::NewFile {
                    panel,
                    parent,
                    name,
                    session,
                },
                Some(BgResult::NewFile(res)),
            ) => match res {
                Ok(path) => {
                    self.undo.push(match session {
                        Some(session) => UndoOp::RemoteNewFile { session, path },
                        None => UndoOp::NewFile { path },
                    });
                    self.after_fs_op(
                        panel,
                        &parent,
                        Some(&name),
                        crate::tr!("파일 생성: {name}", "File created: {name}"),
                    );
                }
                Err(e) => {
                    self.reload_both();
                    self.tell_item_failure(
                        crate::i18n::t("파일 만들기 실패", "New file failed"),
                        &name,
                        &e.to_string(),
                    );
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
                    self.tell_item_failure(
                        crate::i18n::t("이름 변경 실패", "Rename failed"),
                        &format!("{} → {name}", from.display()),
                        &e.to_string(),
                    );
                    self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                }
            },
            (BgKind::RemoteDelete { panel, cwd, paths }, Some(BgResult::RemoteDelete(res))) => {
                self.du_changed();
                // Even a failed rm -rf may have removed some of the items.
                self.clear_selection(panel, &cwd, &paths);
                let session = self.panels[panel].location.session();
                if let Some(host) = session.map(|s| s.name.clone()) {
                    self.follow_removed(Some(&host), &paths);
                }
                self.reload_both();
                if let Err(e) = &res
                    && !self.running
                {
                    self.quit_problems.push(crate::tr!(
                        "원격 영구 삭제 실패: {e} · 일부는 이미 지워졌을 수 있음",
                        "Remote delete failed: {e} · part of it may already be deleted"
                    ));
                } else if let Err(e) = &res {
                    let n = paths.len();
                    let mut details = vec![e.clone()];
                    details.extend(paths.iter().map(|p| p.display().to_string()));
                    let failure = fail_glue::about(
                        Failure::new(
                            crate::i18n::t("원격 영구 삭제 실패", "Remote delete failed"),
                            crate::tr!("지우려던 항목 {n}개", "{n} items were to be deleted"),
                            details,
                        )
                        .note(crate::i18n::t(
                            "일부는 이미 지워졌을 수 있음",
                            "Part of it may already be deleted",
                        ))
                        .on(self.panels[panel]
                            .location
                            .session()
                            .map(|s| s.name.clone())),
                        &paths,
                        "",
                    );
                    self.tell_failure(failure);
                }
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
            (
                BgKind::RemoteAccess {
                    panel,
                    session,
                    cwd,
                    remote,
                },
                Some(BgResult::RemoteAccess(res)),
            ) => self.finish_remote_access(panel, session, cwd, remote, res),
            (BgKind::LocalGoto { panel, spot }, Some(BgResult::LocalGoto(res))) => {
                self.finish_local_goto(panel, &spot, res)
            }
            (
                BgKind::RemoteCd {
                    panel,
                    session,
                    spot,
                },
                Some(BgResult::RemoteCd(res)),
            ) => self.finish_remote_goto(panel, &session, &spot, res),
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
                self.du_changed();
                self.finish_trash_restore(panel, result, unknown, list);
            }
            (BgKind::TrashPurge { panel }, Some(BgResult::TrashPurge(report, list))) => {
                self.du_changed();
                let _ = self.apply_trash_listing_all(panel, &list);
                let skipped = report.skipped;
                if report.error.is_some() || skipped > 0 {
                    let purged = report.purged;
                    let mut details: Vec<String> = report.error.iter().cloned().collect();
                    if skipped > 0 {
                        details.push(crate::tr!(
                            "휴지통 항목이 바뀌어 건너뜀 {skipped}개",
                            "{skipped} skipped (trash changed)"
                        ));
                    }
                    let mut failure = Failure::new(
                        crate::i18n::t("휴지통에서 영구 삭제 실패", "Delete from trash failed"),
                        crate::tr!(
                            "영구 삭제: {purged}개",
                            "Permanently deleted: {purged} items"
                        ),
                        details,
                    );
                    if report.error.is_some() {
                        failure = failure.note(crate::i18n::t(
                            "일부는 이미 지워졌을 수 있음",
                            "Part of it may already be deleted",
                        ));
                    }
                    self.tell_failure(failure);
                }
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
                self.settings_reloaded();
                self.start_history();
                // a set the new config no longer has falls back to the default
                let sets = self.settings.columns.len();
                for p in &mut self.panels {
                    if p.col_set >= sets {
                        p.col_set = 0;
                    }
                }
                self.apply_theme();
                self.apply_lang();
                // after the language: the pages are written in it
                self.renew_key_texts();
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
            (BgKind::ConfigReload, Some(BgResult::SettingsKept(why))) => self.keep_settings(why),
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
            (BgKind::Undo, Some(BgResult::Undo(done, gone))) => {
                self.du_changed();
                self.older_undo_back();
                if let Some(retry) = done.retry {
                    self.undo.push(retry);
                }
                // a list names its entries by path: after a rename was undone
                // the entry takes its old path, or it would drop out
                let mut back = [done.moved.as_slice(), done.back.as_slice()].concat();
                if let (Some((from, to)), Ok(_)) = (self.undone_rename.take(), &done.message) {
                    for p in &mut self.panels {
                        p.list_renamed(&to, &from);
                    }
                    back.push((to, from));
                }
                for p in &mut self.panels {
                    p.list_moved(&done.moved);
                }
                self.follow_favorites(back);
                let (host, _) = std::mem::take(&mut self.undone_gone);
                self.follow_removed(host.as_deref(), &gone);
                self.reload_both();
                // (names in it may hold a line break)
                let failed = done.message.is_err();
                let (Ok(msg) | Err(msg)) = done.message;
                let msg = crate::search_view::clean(&msg);
                // names left behind have a dialog of their own
                if failed && !self.undo_refused && done.stranded.is_empty() {
                    self.tell_failure(Failure::new(
                        crate::i18n::t("되돌리기 실패", "Undo failed"),
                        msg.clone(),
                        Vec::new(),
                    ));
                }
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
                    if !self.running {
                        // nobody will see the status line: `quit_jobs` prints it
                        self.quit_problems.push(msg.clone());
                    }
                }
                if changes && (self.running || queued.is_none()) {
                    self.tell_failure(Failure::new(
                        crate::i18n::t("작업 실패", "Operation failed"),
                        msg.clone(),
                        Vec::new(),
                    ));
                }
                self.older_undo_back();
                // an undo's worker died: what it was to take away may be gone
                let (host, gone) = std::mem::take(&mut self.undone_gone);
                self.follow_removed(host.as_deref(), &gone);
                self.reload_both();
                self.status = Some(msg);
            }
        }
        self.pump_queue();
        true
    }

    /// A batch rename stopped: say why, and what could not be put back.
    fn batch_rename_failed(&mut self, e: crate::rename::BatchError) {
        for p in &mut self.panels {
            p.list_moved(&e.moved);
        }
        self.follow_favorites(e.moved.clone());
        self.reload_both();
        let said = crate::search_view::clean(&e.message);
        let mut msg = crate::tr!("오류: {said}", "Error: {said}");
        if e.rolled_back {
            msg.push_str(crate::i18n::t(
                " · 모두 원래대로 되돌림",
                " · everything put back",
            ));
        }
        if e.stranded.is_empty() {
            self.tell_failure(Failure::new(
                crate::i18n::t("이름 변경 실패", "Rename failed"),
                msg.clone(),
                Vec::new(),
            ));
        }
        self.status = Some(msg);
        self.notice_stranded(&e.cause, &e.stranded);
    }

    /// Names left behind by a failed rename batch (or its undo) get a dialog
    /// that cannot be missed; one that is already open is not replaced, so
    /// they go to the status line instead.
    fn notice_stranded(&mut self, cause: &str, stranded: &[(String, String)]) {
        if stranded.is_empty() {
            return;
        }
        if !self.calm() || !self.running {
            // something else has the keyboard (or a window is open), or the
            // app is stopping (`leftover_notices` is printed at exit): the
            // names go to the status line now and the notice waits its turn
            let left: Vec<String> = stranded.iter().map(|(n, o)| format!("{n} → {o}")).collect();
            let more = self.status.take().unwrap_or_default();
            let left = crate::search_view::clean(&left.join(", "));
            self.status = Some(format!("{more} · {left}"));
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
            )
            .reflow(),
            PendingAction::Notice,
        ));
    }

    /// The rename-failure notices that never got their turn, to print at
    /// exit (names made safe for a terminal).
    pub fn leftover_notices(&self) -> Vec<String> {
        self.stranded_waiting
            .iter()
            .map(|(cause, left)| {
                let names: Vec<String> = left.iter().map(|(n, o)| format!("{n} → {o}")).collect();
                crate::search_view::clean(&format!("{cause}: {}", names.join(", ")))
            })
            .collect()
    }

    /// Show a rename-failure notice that had to wait.
    fn open_waiting_stranded(&mut self) {
        if self.stranded_waiting.is_empty() || !self.calm() || !self.running {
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
                let name = remote.display().to_string();
                self.tell_item_failure(
                    crate::i18n::t("내려받기 실패", "Download failed"),
                    &name,
                    &e,
                );
                self.status = Some(crate::tr!("오류: {e}", "Error: {e}"));
                return;
            }
        };
        match purpose {
            FetchPurpose::Edit => self.begin_remote_edit(session, remote, copy, panel, false),
            FetchPurpose::ViewerEdit => {
                self.begin_remote_edit(session, remote, copy, panel, true);
            }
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
        match self.pending_run.take() {
            Some(mut job) => {
                job.temp = Some(dir);
                let ticket = self.next_id();
                if let Some((_, old)) = self.waiting_run.take()
                    && old.key != job.key
                {
                    let gone = crate::search_view::clean(&old.name.to_string_lossy());
                    let gone = crate::tr!("{gone} 실행 취소", "{gone} will not be run");
                    self.status = Some(gone.clone());
                    self.waiting_instead = Some((Ticket::Run(ticket), gone));
                }
                self.waiting_run = Some((ticket, job));
            }
            None => self.keep_temp.push(dir),
        }
    }

    /// A job deleted or moved away `gone` on `host` (`None`: this
    /// computer). A panel inside one of them goes to the folder above once
    /// the reload that follows finds its folder gone (the loader looks, not
    /// the UI thread).
    fn follow_removed(&mut self, host: Option<&str>, gone: &[PathBuf]) {
        for panel in &mut self.panels {
            if panel.location.session().map(|s| s.name.as_str()) == host {
                panel.watch_removed(gone);
            }
        }
    }

    /// Panel `idx` finished the load `id`: when that took it out of a folder
    /// that vanished, the cursor goes to where the folder was.
    fn settle_left(&mut self, idx: usize, id: u64) {
        if let Some((_, gone)) = self.leaving[idx].take_if(|l| l.0 == id) {
            self.panels[idx].cursor_where(&gone);
        }
    }

    /// The folder of panel `idx` is not there any more: when a job took it
    /// away, go to the folder above. (A server that does not answer tells
    /// nothing about the folder.)
    fn leave_removed(&mut self, idx: usize) {
        let session = self.panels[idx].location.session();
        if session.is_some_and(|s| !s.is_alive()) {
            return;
        }
        if let Some((dir, gone)) = self.panels[idx].take_folder_above() {
            let id = self.next_id();
            let req = self.panels[idx].begin_change_dir(id, dir, None, LoadKind::Parent);
            self.leaving[idx] = Some((id, gone));
            self.dispatch(idx, req);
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
        if !crate::platform::same_dir(&panel.cwd, cwd) {
            return;
        }
        for p in paths {
            if let Some(key) = panel.key_of(p) {
                panel.selected.remove(&key);
            }
        }
    }

    fn tick_job(&mut self) -> bool {
        if !self.running {
            return false; // `quit_job` reads how it ended and prints it
        }
        let Some(job) = self.job.as_mut() else {
            return false;
        };
        let events = job.handle.try_events();
        if events.is_empty() {
            return false;
        }
        if events.iter().any(|e| matches!(e, JobEvent::Started { .. })) {
            let id = job.id;
            self.job_began(id);
        }
        let Some(job) = self.job.as_mut() else {
            return false;
        };
        let mut finished = None;
        for ev in &events {
            job.view.apply(ev);
            match ev {
                // asked once the user is not busy with something else
                JobEvent::Conflict { dest } => {
                    self.ask_put_aside = false;
                    self.pending_conflict = Some(dest.clone());
                    self.queue.set_asking(job.id, true);
                }
                JobEvent::Large { bytes } => {
                    self.ask_put_aside = false;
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
        // what a delete or a move changed shows in the sizes
        self.du_changed();
        self.pending_conflict = None;
        self.pending_large = None;
        self.ask_job = None;
        self.ask_open = None;
        self.ask_put_aside = false;
        // Partial moves are undoable whatever the outcome.
        if job.kind == JobKind::Move
            && (!report.moved.is_empty() || !report.removed_dirs.is_empty())
        {
            self.undo.push(UndoOp::Move {
                pairs: report.moved.clone(),
                removed_dirs: report.removed_dirs.clone(),
                marks: report.marks.clone(),
            });
        }
        // Nothing brings a permanent delete back. Undo says so on its next
        // press, instead of undoing an older operation the user did not mean.
        // A folder that failed part way counts too: some of it is gone.
        // A worker that died is the same: what it had done is not known.
        let died = matches!(report.outcome, OpOutcome::Failed(_));
        if job.kind == JobKind::Delete && (report.copied > 0 || report.partial > 0 || died) {
            self.undo.push(UndoOp::PermanentDelete {
                count: report.copied,
                partial: if died {
                    report.partial.max(1)
                } else {
                    report.partial
                },
            });
        }
        // (the selection of the sources left it when the job was confirmed)
        let mut status = if job.kind == JobKind::Delete {
            delete_summary(&report)
        } else {
            job_summary(job.kind, &report)
        };
        // A conflict dialog may still be open for a job that just ended.
        if matches!(
            self.dialog,
            Some((_, PendingAction::Conflict | PendingAction::ExtractLarge))
        ) {
            self.dialog = None;
        }
        let (paths, exact, itemized, host) = self
            .queue
            .get(job.id)
            .map(|j| {
                let m = &j.meta;
                (m.paths.clone(), m.exact, m.itemized, m.host.clone())
            })
            .unwrap_or_default();
        if matches!(job.kind, JobKind::Delete | JobKind::Move) {
            self.follow_removed(host.as_deref(), &paths);
        }
        // only what did arrive, and only on this computer
        if job.kind == JobKind::Move && host.is_none() {
            self.follow_favorites(report.moved.clone());
        }
        let end = ending(exact, itemized, &paths, &report);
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
        let label = self.queue.get(job.id).map_or("", |j| j.meta.kind.label());
        if let Some(failure) = fail_glue::job_failure(job.kind, label, &report, &status) {
            let failure = self.about_job(job.id, failure.on(host));
            self.tell_failure(failure);
        }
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
    /// or menu a question could take keys from, nor one about to come back.
    fn calm(&self) -> bool {
        self.windows_in_the_way() == 0
    }

    /// The windows that have the screen or the keyboard, a bit for each. The
    /// lowest bit is the full screen log follow (see [`view_name`]). The
    /// tool windows are not among them: a question opens over those.
    fn windows_in_the_way(&self) -> u32 {
        [
            self.follow_full(),
            self.viewer.is_some(),
            self.dialog.is_some(),
            self.under_quit.is_some(),
            self.cmdline.is_some(),
            self.filter_input.is_some(),
            self.tree.is_some(),
            self.screen.is_some(),
            self.follow.as_ref().is_some_and(|f| f.core.input.is_some()),
            self.pane_typing(),
            self.search.is_some(),
            self.jump.is_some(),
            self.palette.is_some(),
            self.dir_jump.is_some(),
            // the diff over the Git window is a view inside it
            self.compare.is_some() && self.git.is_none(),
            self.dircmp.is_some(),
            self.cleanup.is_some(),
            self.rename.is_some(),
            self.menu.is_some(),
            self.job_list.is_some(),
            self.alias_view.is_some(),
            self.props.open.is_some(),
            self.server_ui.form.is_some(),
            self.cron_form.is_some() || self.git_write.form.is_some(),
        ]
        .iter()
        .rev()
        .fold(0, |bits, &open| (bits << 1) | u32::from(open))
            | if self.git.as_ref().is_some_and(GitPane::asks) {
                TRUST_BIT
            } else {
                0
            }
            | if self.shell_takes_keys() {
                SHELL_BIT
            } else {
                0
            }
            | if self.jobwin.is_open() || self.quit_block.is_open() {
                jobwin_glue::WINDOW_BIT
            } else {
                0
            }
    }

    fn faillog_typing(&self) -> bool {
        self.faillog_takes_keys() && self.faillog.as_ref().is_some_and(|p| p.typing())
    }

    /// A filter is being typed in a tool window.
    fn pane_typing(&self) -> bool {
        self.git_typing()
            || self.faillog_typing()
            || (self.docker_takes_keys() && self.docker.as_ref().is_some_and(|p| p.typing()))
            || (self.services_takes_keys() && self.services.as_ref().is_some_and(|p| p.typing()))
            || (self.packages_takes_keys() && self.packages.as_ref().is_some_and(|p| p.typing()))
            || (self.monitor_takes_keys() && self.monitor.as_ref().is_some_and(|p| p.typing_now()))
            || self.tool_log().is_some_and(FollowPane::typing)
    }

    /// Ask a job's question once nothing else has the keyboard. Until then
    /// the worker waits (it can still be cancelled) and the UI goes on.
    fn open_pending_conflict(&mut self) {
        // the job window does not hold a question back, nor does what a
        // refused quit set aside
        let under = if self.quit_block.is_open() {
            self.under_quit.take()
        } else {
            None
        };
        let blocked = self.windows_in_the_way() & !jobwin_glue::WINDOW_BIT != 0;
        if under.is_some() {
            self.under_quit = under;
        }
        if blocked || !self.running {
            return;
        }
        let Some(id) = self.job.as_ref().map(|j| j.id) else {
            return;
        };
        // it opens when the user asks for it, at once for the job just
        // confirmed, and for any other job once the user pauses
        let wanted = self.ask_wanted == Some(id);
        let paused = !wanted && self.ask_fresh != Some(id);
        // with its window up the user is looking at this job: no wait
        let watched = (self.jobwin.shows(id) || self.quit_block.is_open()) && !self.ask_put_aside;
        if paused && !watched && !self.paused_for_a_question() {
            return;
        }
        // keys already on their way must not answer a question nobody asked
        // for just now; one asked for has no guard, but typing signs start one
        self.ask_ignore_until =
            (!wanted && !self.ask_guard.is_zero()).then(|| (self.mono)() + self.ask_guard);
        if wanted {
            self.ask_unasked = None;
        } else if paused {
            self.ask_unasked = Some(id);
        }
        self.ask_by_user = wanted;
        if wanted || paused {
            // the job's next questions follow at once, as long as no other
            // key is pressed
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

    /// May a question nobody asked for open now: one waits, nothing at all
    /// is on top of the panels, and no key has come for [`App::ask_idle`].
    fn paused_for_a_question(&self) -> bool {
        let Some(wait) = self.ask_idle else {
            return false;
        };
        (self.pending_conflict.is_some() || self.pending_large.is_some())
            && !self.ask_put_aside
            // drawn over the panels or taking keys first, though `calm`
            && self.leader.is_none()
            && self.tool_lead.is_none()
            && self.hangul_notice.is_none()
            && self.splash.is_none()
            && self.fail_box.is_empty()
            // a log follow with the focus keeps its keys
            && !self.follow_takes_keys()
            && self
                .last_input
                .is_none_or(|at| (self.mono)().saturating_duration_since(at) >= wait)
    }

    /// The user is back (the window has the focus again, a program gave the
    /// terminal back): the wait before a question starts over.
    pub fn note_return(&mut self) {
        #[cfg(test)]
        {
            self.returns += 1;
        }
        self.last_input = Some((self.mono)());
        // another hdir may have changed them meanwhile
        self.check_favorites();
    }

    /// A program (editor, shell, ssh login) has given the terminal back.
    pub fn terminal_returned(&mut self) {
        // a modifier let go while the program had the terminal was never
        // reported
        self.release_modifiers();
        self.note_return();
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

    fn open_new_file(&mut self) {
        self.status = None;
        let at = self.panels_at();
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("새 파일", "New file"),
                crate::i18n::t("파일 이름:", "File name:"),
                "",
            ),
            PendingAction::NewFile { at },
        ));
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
        let from = panel.entry_path(e);
        // a list's entries are named by their paths: the name is the file's
        let name = if panel.is_list() {
            e.name.clone()
        } else {
            e.os_name.to_string_lossy().into_owned()
        };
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

    /// F8 (and Shift+F8 on a remote panel, which has no trash).
    fn open_trash(&mut self) {
        let names = self.selected_or_current();
        if names.is_empty() || self.refuse_unread(&names) {
            return;
        }
        let cwd = self.active_panel().cwd.clone();
        if let Some(session) = self.active_panel().location.session().cloned() {
            self.ask_remote_delete(session, cwd, names);
            return;
        }
        let mut paths: Vec<PathBuf> = names
            .iter()
            .map(|n| self.active_panel().path_of(n))
            .collect();
        let mut names = names;
        if self.active_panel().is_list() {
            // a folder takes what is in it along: the file would be gone
            // when its turn came
            paths = crate::feed::drop_nested(paths);
            names = paths
                .iter()
                .filter_map(|p| self.active_panel().key_of(p))
                .collect();
        }
        self.ask_trash(paths, &names);
    }

    /// No trash on a remote host: a red two-button permanent-delete question
    /// (a bare Enter cancels) for `names` in `cwd` on the server of `session`
    /// (for the active panel).
    fn ask_remote_delete(
        &mut self,
        session: Arc<RemoteSession>,
        cwd: PathBuf,
        names: Vec<OsString>,
    ) {
        self.status = None;
        // the du pane can ask while the keys are on the other panel: the
        // delete belongs to the panel showing that server
        let on_server = |i: usize| {
            self.panels[i]
                .location
                .session()
                .is_some_and(|s| Arc::ptr_eq(s, &session))
        };
        let panel = [self.active, 1 - self.active]
            .into_iter()
            .find(|&i| on_server(i))
            .unwrap_or(self.active);
        self.dialog = Some((
            Self::remote_delete_dialog(&session.name, &names, &[]),
            PendingAction::RemoteDelete {
                panel,
                session,
                cwd,
                names,
            },
        ));
    }

    /// The question before `paths` go to the trash; `names` are what it lists.
    fn ask_trash(&mut self, paths: Vec<PathBuf>, names: &[OsString]) {
        if let Some(why) = paths
            .iter()
            .find_map(|p| crate::platform::plain_only(p).err())
        {
            // the recycle bin reads plain paths: it would take the look-alike
            self.status = Some(why);
            return;
        }
        let msg = dialog::name_list(names);
        self.status = None;
        self.dialog = Some((
            Dialog::confirm(crate::i18n::t("휴지통으로 이동", "Move to trash"), msg).reflow(),
            PendingAction::Trash { paths },
        ));
    }

    /// Shift+F8: ask, in red, before deleting the selection (or the cursor
    /// item) for good. The exact paths and what each one is are taken now,
    /// from what the panel shows, and the worker deletes those and no others.
    fn open_delete_permanent(&mut self) {
        // never next to another job, and never waiting in line: it is asked
        // for when nothing else runs or waits
        if self.busy() {
            self.status = Some(self.perm_busy_msg());
            return;
        }
        let names = self.selected_or_current();
        let panel = self.active_panel();
        let cwd = panel.cwd.clone();
        // a name that is no longer in the listing (not in `entries` nor in
        // the unfiltered `all`) is one the user cannot see: it is left out
        // one map for the whole selection, not a search per name; what is
        // shown wins over the unfiltered list
        let mut by_name: std::collections::HashMap<&std::ffi::OsStr, &crate::panel::Entry> = panel
            .all
            .iter()
            .map(|e| (e.os_name.as_os_str(), e))
            .collect();
        by_name.extend(panel.entries.iter().map(|e| (e.os_name.as_os_str(), e)));
        let (targets, listed): (Vec<PermTarget>, Vec<Listed>) = names
            .iter()
            .filter_map(|n| {
                let e = by_name.get(n.as_os_str())?;
                let kind = PermKind::of_entry(&e.kind)?;
                Some((
                    PermTarget {
                        path: cwd.join(n),
                        kind,
                        record: None,
                        listing_stale: false,
                    },
                    Listed {
                        kind,
                        size: e.size,
                        modified: e.modified,
                    },
                ))
            })
            .unzip();
        if targets.is_empty() {
            return;
        }
        let message = permanent_delete_lines(&targets);
        self.start_perm_records(&targets, listed);
        self.status = Some(perm_checking_msg());
        self.dialog = Some((
            // red, with Cancel highlighted: a bare Enter deletes nothing
            Dialog::danger_choice(
                crate::i18n::t(
                    "영구 삭제 (휴지통 안 거침)",
                    "Delete permanently (skips the trash)",
                ),
                message,
                crate::i18n::t("삭제", "Delete"),
                crate::i18n::t("취소", "Cancel"),
            )
            .reflow(),
            PendingAction::DeletePermanent {
                panel: self.active,
                cwd,
                targets,
            },
        ));
    }

    /// The `삭제` answer of the red question. The delete goes through the job
    /// line like the others (so Esc, Alt+J and the quit question see it), but
    /// only when nothing else runs or waits, and it must start at once: a
    /// permanent delete never waits behind another job and then runs on its
    /// own.
    fn run_permanent_delete(&mut self, targets: Vec<PermTarget>, asked: &[JobId]) {
        if self.busy() || self.quitting || self.leaving() {
            self.status = Some(self.perm_busy_msg());
            return;
        }
        let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
        let from = sources_label(&paths);
        let to = crate::i18n::t("영구 삭제", "Delete for good").to_string();
        let what = What::Purge(DeleteSpec {
            targets,
            home: self.home_dir.clone(),
            system: self.system_dirs.clone(),
            blockers: self.queue.blockers(asked),
        });
        self.enqueue(Plan::new(
            tasks::Kind::Purge,
            from,
            to,
            paths,
            what,
            JobKind::Delete,
        ));
        // not started by the enqueue (the line was full, or something held
        // the slot): take it out again, it must not wait and start later
        if self.job.as_ref().is_none_or(|j| j.kind != JobKind::Delete) {
            let removed = self.queue.drop_waiting();
            if removed > 0 {
                self.status = Some(self.perm_busy_msg());
            }
        }
    }

    // ---- trash view ----

    /// Make panel `i` (0 left, 1 right) the active one, as Tab would.
    /// The location menu of a side; one that is not on screen comes first.
    fn connect_side(&mut self, i: usize) {
        if self.one_panel() {
            self.focus_panel(i);
        }
        self.open_location_menu(i);
    }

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
        let Some(action) = self.settings.keymap.lookup(Context::Trash, &key) else {
            if !self.open_leader(&key, Context::Trash) {
                self.hint_unbound(&key, Context::Trash);
            }
            if matches!(key.code, KeyCode::F(_)) {
                self.status = Some(
                    crate::i18n::t("휴지통에서는 사용할 수 없음", "Not available in trash").into(),
                );
            }
            return;
        };
        self.trash_action(action, matches!(key.code, KeyCode::F(_)));
    }

    /// An action of the trash view's keymap (a key, or the leader menu);
    /// `f_key` = it came from a function key.
    fn trash_action(&mut self, action: Action, f_key: bool) {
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
        match action {
            Action::Cancel | Action::Parent => self.close_trash_view(idx),
            Action::SwitchPanel => self.active = 1 - self.active,
            Action::PanelCount => self.toggle_panel_count(),
            Action::FocusLeft => self.focus_panel(0),
            Action::FocusRight => self.focus_panel(1),
            Action::Quit | Action::QuitNoCd => {
                self.quit_or_ask(action == Action::Quit, Context::Trash)
            }
            // Already in the trash view.
            Action::TrashView => {}
            Action::Subshell => self.say_no_shell_in_trash(),
            Action::PanelShell => self.toggle_shell(),
            Action::JobList => self.open_job_list(),
            // its commands are the panel's; here Copy restores and Delete
            // purges, so the palette's labels would mislead
            Action::CommandPalette => {
                self.status = Some(
                    crate::i18n::t(
                        "휴지통에서는 명령 팔레트를 쓸 수 없음 (Esc로 나간 뒤 사용)",
                        "The command palette is not available in the trash (leave with Esc first)",
                    )
                    .into(),
                );
            }
            Action::QuickView => self.toggle_quick_view(),
            // closes an open pane, or says there is nothing to follow here
            Action::FollowLog => self.toggle_follow(),
            // Shift+F8 is the same as F8 here: the trash view only purges
            Action::Delete | Action::DeletePermanent => self.open_trash_purge(),
            Action::EmptyTrash => self.open_trash_empty(),
            Action::SelectAll => {
                if let Some(v) = self.trash_views[idx].as_mut() {
                    let n = v.select_all();
                    self.status = v
                        .selection_summary()
                        .or_else(|| Some(crate::tr!("{n}개 선택", "{n} selected")));
                }
            }
            Action::SelectOlder => self.open_trash_select_older(),
            Action::Sort => self.toggle_trash_sort(),
            Action::Copy | Action::Enter => self.open_trash_restore(),
            Action::CursorUp => moved(self, &TrashView::move_up),
            Action::CursorDown => moved(self, &TrashView::move_down),
            Action::PageUp => moved(self, &|v| v.page_up(page)),
            Action::PageDown => moved(self, &|v| v.page_down(page)),
            Action::Home => moved(self, &TrashView::home),
            Action::End => moved(self, &TrashView::end),
            Action::ToggleSelect => moved(self, &TrashView::toggle_current),
            _ => {
                if f_key {
                    self.status = Some(
                        crate::i18n::t("휴지통에서는 사용할 수 없음", "Not available in trash")
                            .into(),
                    );
                }
            }
        }
    }

    /// The trash view of the active panel once its listing has been read and
    /// holds something; else says why not.
    fn listed_trash(&mut self) -> Option<&TrashView> {
        let view = self.trash_views[self.active].as_ref()?;
        let why: String = if view.loading {
            crate::i18n::t("휴지통 읽는 중…", "Reading the trash…").into()
        } else if let Some(err) = &view.error {
            err.clone()
        } else if view.entries.is_empty() {
            crate::i18n::t("휴지통이 비어 있음", "The trash is empty").into()
        } else {
            return Some(view);
        };
        self.status = Some(why);
        None
    }

    /// `+` in the trash view: ask for the age, 30 days filled in.
    fn open_trash_select_older(&mut self) {
        if self.listed_trash().is_none() {
            return;
        }
        self.status = None;
        self.show_trash_select_older("30");
    }

    fn show_trash_select_older(&mut self, initial: &str) {
        self.dialog = Some((
            Dialog::input(
                crate::i18n::t("오래된 항목 선택", "Select old items"),
                crate::i18n::t(
                    "며칠 이상 지난 항목 (1-36500):",
                    "Deleted at least this many days ago (1-36500):",
                ),
                initial,
            ),
            PendingAction::TrashSelectOlder { panel: self.active },
        ));
    }

    /// Only selects: deleting stays F8 with its own question.
    fn select_trash_older(&mut self, panel: usize, text: &str) {
        let Some(days) = trash::parse_days(text) else {
            // back to the input with the text, to fix it
            self.show_trash_select_older(text);
            self.status = Some(
                crate::i18n::t(
                    "1부터 36500까지의 정수를 입력하세요",
                    "Type a whole number from 1 to 36500",
                )
                .into(),
            );
            return;
        };
        let now = crate::clock::unix_secs((self.clock)());
        let Some(view) = self.trash_views[panel].as_mut() else {
            return;
        };
        let found = view.select_older_than(days, now);
        let summary = view.selection_summary();
        self.status = if found > 0 {
            summary
        } else {
            let mut s = crate::tr!(
                "{days}일 이상 지난 항목이 없음",
                "No item was deleted {days} or more days ago"
            );
            // F8 still acts on what was selected before
            if let Some(kept) = summary {
                s.push_str(&crate::tr!(
                    " · 기존 선택 유지: {kept}",
                    " · selection kept: {kept}"
                ));
            }
            Some(s)
        };
    }

    /// Ctrl+S in the trash view: newest first / largest first.
    fn toggle_trash_sort(&mut self) {
        let Some(view) = self.trash_views[self.active].as_mut() else {
            return;
        };
        view.set_sort(view.sort.other());
        // a running task keeps its own message
        if self.task.is_none() {
            let mut s = crate::tr!("정렬: {}", "Order: {}", view.sort.label());
            if let Some(summary) = view.selection_summary() {
                s = format!("{s} · {summary}");
            }
            self.status = Some(s);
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
        // Of items with the same original path the newest comes back,
        // whatever order the view shows.
        let mut entries = entries;
        trash::sort_newest_first(&mut entries);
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
        // the shell puts it back by the path it knows: where Win32 would read
        // another item (`foo.` for `foo`) nothing is restored
        let (known, risky): (Vec<TrashEntry>, Vec<TrashEntry>) = known.into_iter().partition(|e| {
            e.original_path()
                .is_some_and(|p| crate::platform::plain_only(&p).is_ok())
        });
        if known.is_empty() {
            self.status = risky
                .first()
                .and_then(|e| e.original_path())
                .and_then(|p| crate::platform::plain_only(&p).err());
            return;
        }
        let skipped = unknown.len() + risky.len();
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

    /// F8 (or Shift+F8) in the trash view: the red two-button question whose
    /// bare Enter cancels.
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
        let title = crate::i18n::t("영구 삭제", "Permanent delete");
        msg.insert(0, permanent_head(entries.len()));
        let dialog = Dialog::danger_choice(
            title,
            msg,
            crate::i18n::t("삭제", "Delete"),
            crate::i18n::t("취소", "Cancel"),
        )
        .reflow();
        self.dialog = Some((
            dialog,
            PendingAction::TrashPurge {
                panel: idx,
                entries,
            },
        ));
    }

    /// F7 in the trash view: every item it lists goes for good, after the red
    /// two-button question whose bare Enter cancels. Items trashed after the
    /// listing are not touched.
    fn open_trash_empty(&mut self) {
        let idx = self.active;
        let Some(view) = self.trash_views[idx].as_ref() else {
            return;
        };
        // an unread or failed listing is not an empty trash
        if view.loading {
            self.status = Some(crate::i18n::t("휴지통 읽는 중…", "Reading the trash…").into());
            return;
        }
        if let Some(err) = &view.error {
            self.status = Some(err.clone());
            return;
        }
        if self.busy() {
            self.status = Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
            return;
        }
        let entries: Vec<TrashEntry> = view.entries.clone();
        if entries.is_empty() {
            self.status = Some(crate::i18n::t("휴지통이 비어 있음", "The trash is empty").into());
            return;
        }
        let mut msg: Vec<String> = entries.iter().take(5).map(TrashEntry::name).collect();
        if entries.len() > 5 {
            msg.push(crate::tr!("외 {}개", "and {} more", entries.len() - 5));
        }
        msg.insert(0, permanent_head(entries.len()));
        self.status = None;
        let dialog = Dialog::danger_choice(
            crate::i18n::t("휴지통 비우기", "Empty trash"),
            msg,
            crate::i18n::t("비우기", "Empty"),
            crate::i18n::t("취소", "Cancel"),
        )
        .reflow();
        self.dialog = Some((
            dialog,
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
        if let Some(failure) = fail_glue::restore_failure(&result, unknown) {
            self.tell_failure(failure);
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
                QuestionKey::Later => {
                    self.question_back_to_waiting();
                    self.ask_put_aside = true;
                    return;
                }
                QuestionKey::Elsewhere => {
                    // not for the question: it waits, and the key does what
                    // it does on whatever is underneath. Within the guard it
                    // was typed before the question could be read, so only
                    // later does it put the question aside for good
                    let now = (self.mono)();
                    self.ask_put_aside = self.ask_ignore_until.is_none_or(|u| now >= u);
                    self.question_back_to_waiting();
                    if self.jobwin.is_open()
                        || self.quit_block.is_open()
                        || self.tool_window().is_some()
                    {
                        // never on into the window under it, where Del
                        // cancels or removes; nor do the repeats of a key
                        // held down
                        self.ask_held = Some(HeldAnswer {
                            code: key.code,
                            last: now,
                            repeating: false,
                        });
                    } else {
                        self.handle_key_inner(key);
                    }
                    return;
                }
                QuestionKey::Dialog => {}
            }
        }
        // a held key repeats: it never answers the quit question
        if self.quit_asking() && key.kind != KeyEventKind::Press {
            return;
        }
        if self.quit_guarded(&key) {
            return;
        }
        // the delete question lies on the servers list: ← goes back to it,
        // as Esc does (the buttons are reached with →, Tab or `y`)
        let key = match self.dialog {
            Some((_, PendingAction::ServerDelete { .. }))
                if key.code == KeyCode::Left && key.modifiers.is_empty() =>
            {
                KeyEvent {
                    code: KeyCode::Esc,
                    ..key
                }
            }
            _ => key,
        };
        let before = self.ask_answered;
        self.dispatch_dialog_key(key);
        if self.ask_answered != before {
            let now = (self.mono)();
            self.ask_held = Some(HeldAnswer {
                code: key.code,
                last: now,
                repeating: false,
            });
        }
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
    /// `o` of Overwrite. A letter that is an answer, after a pause, answers a
    /// question the user asked for or just confirmed; in one that came by
    /// itself after a pause (and its follow-ups) it only moves the choice.
    /// Esc is "later", never "cancel".
    fn question_key(&mut self, key: &KeyEvent) -> QuestionKey {
        let now = (self.mono)();
        let mapped = self.dialog_key(*key);
        let chord = mapped
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        // Tab moves the choice only in a question the user asked for; in
        // one that opened by itself it is the key that switches panels
        let tab = matches!(mapped.code, KeyCode::Tab | KeyCode::BackTab);
        let for_question = !chord
            && matches!(
                mapped.code,
                KeyCode::Esc | KeyCode::Enter | KeyCode::Left | KeyCode::Right | KeyCode::Char(_)
            )
            || tab && !chord && self.ask_by_user;
        if !for_question {
            return QuestionKey::Elsewhere;
        }
        let len = self.ask_guard;
        let guarded = self.ask_ignore_until.is_some_and(|u| now < u);
        // a trial on a copy: which option does this letter pick?
        let picks = match (mapped.code, &self.dialog) {
            (KeyCode::Char(_), Some((d, _))) => match d.clone().handle_key(mapped) {
                DialogResult::Chosen(i) => Some(i),
                _ => None,
            },
            _ => None,
        };
        let answer_letter = picks.is_some();
        // a plain key the panel has a use for (`:`, `+`, Space, vim's j/k, ...)
        // is no typing for the question: it does its own work, like a chord
        if matches!(mapped.code, KeyCode::Char(_))
            && !answer_letter
            && self.settings.keymap.lookup(Context::Panel, key).is_some()
        {
            return QuestionKey::Elsewhere;
        }
        // a held key never decides: the terminal says that it is held, or
        // (where no repeat is reported) the timing tells
        let decides = matches!(mapped.code, KeyCode::Enter | KeyCode::Esc) || answer_letter;
        let too_soon =
            mapped.code == KeyCode::Enter && self.ask_enter_after.is_some_and(|u| now < u);
        if self.ask_repeat || too_soon || (decides && key.kind == KeyEventKind::Repeat) {
            return QuestionKey::Swallow;
        }
        let typing = matches!(mapped.code, KeyCode::Char(_)) && !answer_letter;
        if guarded || typing {
            self.ask_ignore_until = (!len.is_zero()).then(|| now + len);
            return QuestionKey::Swallow;
        }
        self.ask_ignore_until = None;
        if mapped.code == KeyCode::Esc {
            return QuestionKey::Later;
        }
        if let Some(i) = picks
            && self.ask_unasked.is_some()
            && self.ask_unasked == self.ask_job
            && let Some((Dialog::Choice { selected, .. }, _)) = &mut self.dialog
        {
            // one letter is too little to overwrite on: Enter answers, and
            // not one that comes with it
            *selected = i;
            self.ask_enter_after = (!len.is_zero()).then(|| now + len);
            return QuestionKey::Swallow;
        }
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

    /// While the quit question shows, a quit key (as bound in the table the
    /// question was opened from) answers yes and its own cd choice wins: it is the latest thing
    /// the user said. A held key (Repeat) does not count, and the keys that
    /// already mean yes/no keep that meaning.
    /// The quit question opened by typing: every key but Esc / `n` is
    /// swallowed and restarts the guard (a typist is not answering).
    fn quit_guarded(&mut self, key: &KeyEvent) -> bool {
        let Some(until) = self.quit_guard else {
            return false;
        };
        if !self.quit_asking() && !self.cancel_all_asking() {
            self.quit_guard = None;
            return false;
        }
        let now = (self.mono)();
        if now >= until {
            self.quit_guard = None;
            return false;
        }
        let cancel = matches!(
            self.dialog_key(*key).code,
            KeyCode::Esc | KeyCode::Char('n' | 'N')
        ) && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if cancel {
            return false;
        }
        self.quit_guard = Some(now + self.ask_guard);
        true
    }

    fn quit_key_answers_yes(&mut self, key: &KeyEvent) -> bool {
        // (never "end by force?": only its button answers that)
        let Some((Dialog::Confirm { .. }, PendingAction::Quit { ctx, .. })) = self.dialog else {
            return false;
        };
        if key.kind != KeyEventKind::Press
            || (matches!(
                key.code,
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char('y' | 'Y' | 'n' | 'N')
            ) && !key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT))
            // a cancel key of the user's own is an answer too, and it wins
            || self.settings.keymap.lookup(Context::Dialog, key) == Some(Action::Cancel)
        {
            return false;
        }
        match self.settings.keymap.lookup(ctx, key) {
            Some(a @ (Action::Quit | Action::QuitNoCd)) => {
                self.dialog = None;
                self.quit_unless_refused(a == Action::Quit, ctx);
                true
            }
            _ => false,
        }
    }

    fn dispatch_dialog_key(&mut self, key: KeyEvent) {
        if self.quit_key_answers_yes(&key) {
            return;
        }
        let key = self.dialog_key(key);
        let perm_ready = self.perm_ready();
        // monotonic: a wall clock set back or forward changes nothing here
        let now_ms = self.mono_ms();
        let burst = self.burst;
        let Some((dlg, act)) = self.dialog.as_mut() else {
            return;
        };
        let is_perm = matches!(act, PendingAction::DeletePermanent { .. });
        let is_update = matches!(act, PendingAction::Update(_));
        // a key read together with others is part of a paste, not a decision
        if burst {
            dlg.note_key(now_ms);
        }
        let mut result = dlg.handle_key_at(key, Some(now_ms));
        // an Enter on Delete that was passed over: say so
        if result == DialogResult::Pending
            && key.code == KeyCode::Enter
            && key.kind == KeyEventKind::Press
            && matches!(
                dlg,
                Dialog::Choice {
                    danger: true,
                    selected: 0,
                    ..
                } | Dialog::Choice {
                    guarded: Some(_),
                    selected: 0,
                    ..
                }
            )
        {
            self.status = Some(crate::tr!(
                "방금 다른 키가 눌려 Enter를 무시함 · 잠시 뒤 다시 누르세요",
                "Enter ignored: another key was just pressed · press it again in a moment"
            ));
        }
        // the identities of the items are taken off the UI thread: until
        // they are in, Delete is not accepted (n / Esc still cancel)
        if result == DialogResult::Chosen(0) && is_perm && !perm_ready {
            result = DialogResult::Pending;
            self.status = Some(perm_checking_msg());
        }
        // a red question, or the commands of an update, that the terminal is
        // too small to show whole is not answered with "yes" (Esc / n still
        // cancel)
        let seen = ratatui::layout::Rect::new(0, 0, self.term_width, self.term_height);
        let red_yes =
            result == DialogResult::Chosen(0) && matches!(dlg, Dialog::Choice { danger: true, .. });
        // nor is a command of which only a part shows
        let cut_command = result == DialogResult::Chosen(0)
            && matches!(act, PendingAction::RunAlias { .. })
            && !dialog::shows_whole(dlg, seen);
        if (red_yes || (is_update && result == DialogResult::Confirmed))
            && !dialog::can_answer_in(dlg, seen)
            || cut_command
        {
            result = DialogResult::Pending;
            self.status = Some(crate::tr!(
                "터미널이 너무 작아 확인할 수 없음: 창을 키우세요",
                "Terminal too small to confirm: make the window bigger"
            ));
        }
        // nor one about packages that was not made for this screen
        if result == DialogResult::Chosen(0)
            && matches!(&self.dialog, Some((_, PendingAction::Packages(job))) if self.packages_unseen(job))
        {
            result = DialogResult::Pending;
        }
        // nor a push or a fetch, on a screen that may no longer show where
        if result == DialogResult::Chosen(0)
            && let Some((_, PendingAction::GitPush(_, size))) = &self.dialog
            && (self.term_width < size.0 || self.term_height < size.1)
        {
            result = DialogResult::Pending;
            self.status = Some(crate::tr!(
                "터미널이 너무 작아 확인할 수 없음: 창을 키우세요",
                "Terminal too small to confirm: make the window bigger"
            ));
        }
        if result == DialogResult::Pending {
            return;
        }
        let Some((_, action)) = self.dialog.take() else {
            return;
        };
        if is_perm {
            self.perm_records = None;
            if self.status.as_deref() == Some(perm_checking_msg().as_str()) {
                self.status = None;
            }
        }
        if matches!(action, PendingAction::Quit { .. })
            && !matches!(result, DialogResult::Confirmed | DialogResult::Chosen(0))
            && !self.ask_guard.is_zero()
            && (self.queue.running().is_some() || self.under_quit.is_some())
        {
            // Esc / n closed it: a held key must not reach the job, or what
            // the question covered, next
            self.esc_guard = Some((self.mono)() + self.ask_guard);
        }
        match (action, result) {
            (PendingAction::RunAlias { cmd, at }, DialogResult::Chosen(0)) => {
                if at == self.panels_at() {
                    self.run_expanded(&cmd);
                } else {
                    self.status = Some(panels_changed_msg().into());
                }
            }
            (PendingAction::RunAlias { .. }, _) => {}
            (PendingAction::Mkdir { at }, DialogResult::Submitted(_))
            | (PendingAction::NewFile { at }, DialogResult::Submitted(_))
            | (PendingAction::Rename { at, .. }, DialogResult::Submitted(_))
            | (PendingAction::Transfer { at, .. }, DialogResult::Submitted(_))
                if at != self.panels_at() =>
            {
                self.status = Some(panels_changed_msg().into());
            }
            (PendingAction::GoToPath, DialogResult::Submitted(text)) => self.run_go_to_path(&text),
            (PendingAction::TrashSelectOlder { panel }, DialogResult::Submitted(text)) => {
                self.select_trash_older(panel, &text);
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
            (PendingAction::NewFile { .. }, DialogResult::Submitted(name)) => {
                if self.busy() {
                    self.status =
                        Some(crate::i18n::t("작업 진행 중", "Operation in progress").into());
                    return;
                }
                let parent = self.active_panel().cwd.clone();
                let session = self.active_panel().location.session().cloned();
                let (p, n, sess) = (parent.clone(), name.clone(), session.clone());
                self.task = Some(BgTask::spawn(
                    BgKind::NewFile {
                        panel: self.active,
                        parent,
                        name,
                        session,
                    },
                    move || {
                        BgResult::NewFile(match sess {
                            Some(s) => remote_ops::new_file(&s, &p, &n),
                            None => fs_ops::make_file(&p, &n).map_err(|e| e.to_string()),
                        })
                    },
                ));
                self.status = Some(crate::i18n::t("파일 생성 중…", "Creating file…").into());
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
                    move || {
                        BgResult::Rename(fs_ops::rename(&f, &n).map(|to| {
                            let mut marks = crate::mark::Marks::default();
                            marks.note(&to);
                            (to, marks)
                        }))
                    },
                ));
                self.status = Some(crate::i18n::t("이름 변경 중…", "Renaming…").into());
            }
            (PendingAction::CleanupTrash { items }, DialogResult::Confirmed) => {
                self.confirm_cleanup_delete(items);
            }
            (PendingAction::CleanupTrashAfterProblem { items, asked }, DialogResult::Chosen(1)) => {
                self.queue_cleanup_delete(items, &asked);
            }
            (PendingAction::Trash { paths }, DialogResult::Confirmed) => {
                if let Some((asked, msg)) = self.earlier_problem(&paths, None) {
                    self.dialog = Some((
                        Self::ask_again_dialog(msg),
                        PendingAction::TrashAfterProblem { paths, asked },
                    ));
                } else {
                    self.queue_trash(paths, &[]);
                }
            }
            (PendingAction::TrashAfterProblem { paths, asked }, DialogResult::Chosen(1)) => {
                self.queue_trash(paths, &asked);
            }
            (PendingAction::Pack { sources, dest_dir }, DialogResult::Submitted(raw)) => {
                let raw = raw.trim();
                let p = PathBuf::from(raw);
                let dest = if p.is_absolute() { p } else { dest_dir.join(p) };
                let name = dest.file_name().and_then(|n| n.to_str()).unwrap_or(raw);
                let Some(kind) = crate::archive::pack_kind_of(name) else {
                    self.status = Some(
                        crate::i18n::t(
                            "지원하지 않는 압축 형식 (.zip 또는 .tar.gz만 가능)",
                            "Unsupported archive format (use .zip or .tar.gz)",
                        )
                        .into(),
                    );
                    return;
                };
                if dest.is_dir() {
                    self.status = Some(
                        crate::i18n::t(
                            "대상 경로가 폴더임: 파일 이름을 지정하세요",
                            "Destination is a folder: specify a file name",
                        )
                        .into(),
                    );
                    return;
                }
                if dest.exists() {
                    self.dialog = Some((
                        // starts on Cancel: the Enter that accepted the name
                        // must not go on to replace a file for good
                        Dialog::danger_choice(
                            crate::i18n::t("덮어쓰기 확인", "Overwrite archive?"),
                            vec![crate::tr!(
                                "이미 있는 파일을 덮어씁니다 · 되돌릴 수 없습니다: {}",
                                "An existing file will be replaced · cannot be undone: {}",
                                dest.display()
                            )],
                            crate::i18n::t("덮어쓰기", "Overwrite"),
                            crate::i18n::t("취소", "Cancel"),
                        ),
                        PendingAction::PackOverwrite {
                            sources,
                            dest,
                            kind,
                        },
                    ));
                } else {
                    self.start_pack(sources, dest, kind, false);
                }
            }
            (
                PendingAction::PackOverwrite {
                    sources,
                    dest,
                    kind,
                },
                DialogResult::Chosen(0),
            ) => {
                self.start_pack(sources, dest, kind, true);
            }
            (PendingAction::Chmod { paths, remote }, DialogResult::Submitted(raw)) => {
                let spec = match crate::perms::parse_chmod_input(&raw) {
                    Ok(s) => s,
                    Err(e) => {
                        self.status = Some(e);
                        return;
                    }
                };
                let n = paths.len();
                let mode = spec.mode;
                let rec = spec.recursive;
                let what = perm_what(&format!("chmod {mode:04o}"), &paths);
                let log = Arc::clone(&self.perm_failed);
                self.spawn_perm(
                    crate::tr!(
                        "권한 변경 중 ({:04o})…",
                        "Changing permissions ({:04o})…",
                        mode
                    ),
                    what,
                    move |cancel| match remote {
                        Some(sess) => server_perm_end(
                            crate::remote_ops::chmod(&sess, mode, rec, &paths, &cancel),
                            "권한 변경",
                            "chmod",
                            crate::tr!(
                                "권한 변경 완료 ({:04o}, {n}개)",
                                "Changed permissions ({:04o}, {n} item(s))",
                                mode
                            ),
                        ),
                        None => local_perm_end(
                            fail_glue::keep_failed(
                                &log,
                                crate::perms::local_chmod(&paths, mode, rec, &cancel)?,
                            ),
                            "권한 변경",
                            "chmod",
                        ),
                    },
                );
            }
            (PendingAction::Chown { paths, remote }, DialogResult::Submitted(raw)) => {
                let spec = match crate::perms::parse_chown_input(&raw) {
                    Ok(s) => s,
                    Err(e) => {
                        self.status = Some(e);
                        return;
                    }
                };
                let arg = spec.to_arg();
                let rec = spec.recursive;
                let n = paths.len();
                let what = perm_what(&format!("chown {arg}"), &paths);
                let log = Arc::clone(&self.perm_failed);
                self.spawn_perm(
                    crate::tr!("소유자 변경 중 ({arg})…", "Changing owner ({arg})…"),
                    what,
                    move |cancel| match remote {
                        Some(sess) => server_perm_end(
                            crate::remote_ops::chown(&sess, &arg, rec, &paths, &cancel),
                            "소유자 변경",
                            "chown",
                            crate::tr!(
                                "소유자 변경 완료 ({arg}, {n}개)",
                                "Changed owner ({arg}, {n} item(s))"
                            ),
                        ),
                        None => local_perm_end(
                            fail_glue::keep_failed(
                                &log,
                                crate::perms::local_chown(&paths, &spec, &cancel)?,
                            ),
                            "소유자 변경",
                            "chown",
                        ),
                    },
                );
            }
            (
                PendingAction::MakeSymlink {
                    target,
                    dest_dir,
                    remote,
                },
                DialogResult::Submitted(raw),
            ) => {
                let name = raw.trim();
                if let Err(e) = crate::perms::validate_link_name(name) {
                    self.status = Some(e);
                    return;
                }
                let link_path = if remote.is_some() {
                    crate::clipboard::full_path(&dest_dir, std::ffi::OsStr::new(name), true)
                } else {
                    dest_dir.join(name)
                };
                let name_owned = name.to_string();
                self.spawn_perm(
                    crate::tr!("심볼릭 링크 생성 중: {name}…", "Creating symlink: {name}…"),
                    format!("ln -s {name}"),
                    move |cancel| match remote {
                        Some(sess) => server_link_end(
                            crate::remote_ops::symlink(&sess, &target, &link_path, &cancel),
                            &name_owned,
                        ),
                        None => {
                            crate::perms::local_symlink(&target, &link_path)?;
                            Ok(PermEnd::Done(crate::tr!(
                                "심볼릭 링크 생성 완료: {name_owned}",
                                "Created symlink: {name_owned}"
                            )))
                        }
                    },
                );
            }
            (PendingAction::Checksum { sha256, md5: _ }, DialogResult::Chosen(0)) => {
                self.copy_raw_text(
                    &sha256,
                    crate::i18n::t("SHA-256 복사됨", "SHA-256 copied").into(),
                );
            }
            (PendingAction::Checksum { sha256: _, md5 }, DialogResult::Chosen(1)) => {
                self.copy_raw_text(&md5, crate::i18n::t("MD5 복사됨", "MD5 copied").into());
            }
            (PendingAction::Checksum { .. }, _) => {}
            (PendingAction::KillProcess { pid, name }, DialogResult::Chosen(0)) => {
                self.run_kill(pid, &name)
            }
            (PendingAction::SudoEdit { path, session }, DialogResult::Chosen(0)) => {
                self.run_sudoedit(path, session)
            }
            (PendingAction::SudoEdit { .. }, _) => {}
            (PendingAction::CronDelete(change), DialogResult::Chosen(0)) => {
                self.run_cron_write(*change)
            }
            (PendingAction::CronDelete(_), _) => {}
            (PendingAction::FailLogClear(seen), DialogResult::Chosen(0)) => {
                self.clear_failures(seen)
            }
            (PendingAction::FailLogClear(_), _) => {}
            (PendingAction::FailLogRemove(entry), DialogResult::Chosen(0)) => {
                self.remove_failure(entry)
            }
            (PendingAction::FailLogRemove(_), _) => {}
            (PendingAction::GitTrust(yes), DialogResult::Chosen(0)) => {
                if let Some(pane) = self.git.as_mut() {
                    pane.trust(yes.0, yes.1);
                }
            }
            (PendingAction::GitTrust(_), _) => {}
            (PendingAction::GitEdit(path), DialogResult::Chosen(0)) => self.edit_or_sudoedit(path),
            (PendingAction::GitEdit(_), _) => {}
            (PendingAction::GitWrite(order), DialogResult::Chosen(0)) => {
                self.start_git_write(*order)
            }
            (PendingAction::GitPush(order, _), DialogResult::Chosen(0)) => {
                self.start_git_write(*order)
            }
            (PendingAction::GitRemote(mut order, names), DialogResult::Chosen(i))
                if i < names.len() =>
            {
                let remote = names.into_iter().nth(i);
                match (&mut order.push, &mut order.fetch) {
                    (Some(push), _) => push.remote = remote,
                    (_, Some(fetch)) => fetch.remote = remote,
                    _ => {}
                }
                self.start_git_write(*order);
            }
            (PendingAction::GitTalk, DialogResult::Chosen(i @ 0..=2)) => {
                use crate::git_do::Order;
                let fetch = crate::git_fetch::Fetch {
                    pull: i == 1,
                    ..Default::default()
                };
                self.start_git_write(match i {
                    2 => Order::push(Default::default()),
                    _ => Order::fetch(fetch),
                });
            }
            (PendingAction::GitRemote(..) | PendingAction::GitTalk, _) => {
                self.status = Some(crate::i18n::t("취소", "Cancelled").into());
            }
            (PendingAction::GitPush(order, _) | PendingAction::GitWrite(order), _)
                if order.fetch.is_some() =>
            {
                self.status =
                    Some(crate::i18n::t("취소: 받지 않음", "Cancelled: not fetched").into());
            }
            (PendingAction::GitPush(..), _) => {
                self.status =
                    Some(crate::i18n::t("취소: push하지 않음", "Cancelled: not pushed").into());
            }
            (PendingAction::GitWrite(order), _) if order.merge.is_some() => {
                self.status = Some(
                    crate::i18n::t(
                        "취소: 받았지만 합치지 않음",
                        "Cancelled: fetched, but not merged",
                    )
                    .into(),
                );
            }
            (PendingAction::GitWrite(_), _) => {
                self.status =
                    Some(crate::i18n::t("취소: 바꾸지 않음", "Cancelled: not changed").into());
            }
            (PendingAction::GitBranch(top), DialogResult::Submitted(name)) => {
                self.make_git_branch(&top, name);
            }
            (PendingAction::GitBranch(_), _) => {}
            (PendingAction::GitStash(top, ask), DialogResult::Submitted(message)) => {
                if ask {
                    self.ask_git_stash_what(top, message);
                } else {
                    self.make_git_stash(&top, message, false);
                }
            }
            (PendingAction::GitStash(..), _) => {}
            (PendingAction::GitStashWhat(top, message), DialogResult::Chosen(n @ (0 | 1))) => {
                self.make_git_stash(&top, message, n == 1);
            }
            (PendingAction::GitStashWhat(..), _) => {}
            (PendingAction::GitStop, DialogResult::Chosen(0)) => self.stop_git_write(),
            (PendingAction::GitStop, _) => {}
            (PendingAction::ServiceOp { op, scope, unit }, DialogResult::Chosen(0)) => {
                self.run_services_op(op, scope, &unit)
            }
            (PendingAction::DockerOp { op, id, name }, DialogResult::Chosen(0)) => {
                self.run_docker_op(op, &id, &name)
            }
            (
                PendingAction::RemoteDelete {
                    panel,
                    session,
                    cwd,
                    names,
                },
                DialogResult::Chosen(0),
            ) => {
                let paths: Vec<PathBuf> = names.iter().map(|n| cwd.join(n)).collect();
                if let Some((_, msg)) = self.earlier_problem(&paths, Some(&session)) {
                    self.dialog = Some((
                        Self::remote_delete_dialog(&session.name, &names, &msg),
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
            (PendingAction::DeletePermanent { targets, .. }, DialogResult::Chosen(0)) => {
                let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
                if let Some((asked, msg)) = self.earlier_problem(&paths, None) {
                    self.dialog = Some((
                        Self::ask_again_dialog(msg),
                        PendingAction::DeletePermanentAfterProblem { targets, asked },
                    ));
                } else {
                    self.run_permanent_delete(targets, &[]);
                }
            }
            (
                PendingAction::DeletePermanentAfterProblem { targets, asked },
                DialogResult::Chosen(1),
            ) => {
                self.run_permanent_delete(targets, &asked);
            }
            (
                PendingAction::RemoteDeleteAfterProblem {
                    panel,
                    session,
                    cwd,
                    names,
                },
                DialogResult::Chosen(0),
            ) => self.run_remote_delete(panel, session, cwd, names),
            (PendingAction::TrashPurge { panel, entries }, DialogResult::Chosen(0)) => {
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
            (PendingAction::Quit { cd, ctx }, DialogResult::Confirmed) => {
                self.quit_unless_refused(cd, ctx);
            }
            // "end by force"
            (PendingAction::Quit { cd, ctx }, DialogResult::Chosen(0)) => {
                self.quit_block.force();
                self.quit_unless_refused(cd, ctx);
            }
            // not ended: what the question held back goes on
            (PendingAction::Quit { .. }, _) => {
                // (the wish to cancel all went with the answer)
                self.quit_block.forget_cancel_all();
                self.pump_queue();
            }
            (PendingAction::CancelAllQuit { cd, ctx }, DialogResult::Chosen(0)) => {
                self.cancel_all_and_quit(cd, ctx);
            }
            (PendingAction::CancelAllQuit { .. }, _) => self.pump_queue(),
            (PendingAction::EndShell, DialogResult::Chosen(0)) => self.end_shell(),
            (PendingAction::EndShell, _) => {}
            (PendingAction::Update(job), DialogResult::Confirmed) => {
                if self.jobs_run() {
                    self.refuse_update();
                } else {
                    self.pending_update = Some(job);
                }
            }
            (PendingAction::Packages(job), DialogResult::Chosen(0)) => self.confirm_packages(*job),
            (PendingAction::Packages(_), _) => {}
            (PendingAction::ExtractLarge, result) => {
                self.answer_job(if result == DialogResult::Chosen(1) {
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
            (PendingAction::FavoriteLabel { target, row }, DialogResult::Submitted(label)) => {
                let at = self.favorites.position_of(&target);
                match at {
                    Some(i) if self.favorites.set_label(i, Some(&label)) => {
                        self.open_favorites(i + 1);
                        self.save_favorites();
                    }
                    Some(_) => {}
                    None => {
                        self.open_favorites(row.min(self.favorites.len()));
                        self.status = Some(
                            crate::i18n::t(
                                "이름을 붙일 즐겨찾기가 없어져 저장하지 않음",
                                "Label not saved: that favorite is gone",
                            )
                            .into(),
                        );
                    }
                }
            }
            (PendingAction::AliasDelete { name }, DialogResult::Chosen(0)) => {
                self.delete_alias(&name);
            }
            (PendingAction::AliasDelete { .. }, _) => {}
            (
                PendingAction::ServerDelete {
                    panel,
                    name,
                    file,
                    seen,
                },
                result,
            ) => {
                let delete = result == DialogResult::Chosen(0);
                self.answer_server_delete(panel, name, file, seen, delete);
            }
            (PendingAction::Conflict, result) => {
                let answer = match result {
                    DialogResult::Chosen(0) => ConflictAnswer::Skip,
                    DialogResult::Chosen(1) => ConflictAnswer::SkipAll,
                    DialogResult::Chosen(3) => ConflictAnswer::Overwrite,
                    DialogResult::Chosen(4) => ConflictAnswer::OverwriteAll,
                    _ => ConflictAnswer::Cancel,
                };
                self.answer_job(answer);
            }
            _ => {}
        }
    }

    /// The entries that an undo's worker had, below those pushed meanwhile.
    fn older_undo_back(&mut self) {
        let Some(older) = self.undo_older.take() else {
            return;
        };
        // (also from a worker that died)
        let mut older = older.lock().unwrap_or_else(|e| e.into_inner());
        let newer = std::mem::replace(&mut self.undo, std::mem::take(&mut *older));
        self.undo.extend(newer);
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
        // saying that nothing brings a permanent delete back is no failure
        self.undo_refused = matches!(op, UndoOp::PermanentDelete { .. });
        self.undone_rename = match &op {
            UndoOp::Rename { from, to, .. } => Some((from.clone(), to.clone())),
            _ => None,
        };
        let (host, gone) = op.takes_away();
        let local = host.is_none();
        self.undone_gone = (host.map(str::to_string), gone.clone());
        let runner = Arc::clone(&self.undo_runner);
        let older = Arc::new(std::sync::Mutex::new(std::mem::take(&mut self.undo)));
        self.undo_older = Some(Arc::clone(&older));
        self.task = Some(BgTask::spawn(BgKind::Undo, move || {
            // (before it is gone, and on this thread: it asks the disk)
            let gone = match local {
                true => gone
                    .iter()
                    .map(|p| crate::platform::spelled_out(p))
                    .collect(),
                false => gone,
            };
            let done = runner(op);
            if let Ok(mut older) = older.lock() {
                older.made_anew(&done.anew);
            }
            BgResult::Undo(done, gone)
        }));
        self.status = Some(crate::i18n::t("되돌리는 중…", "Undoing…").into());
    }

    /// Reload panel `idx` (cursor on `focus` if given) and the other panel when
    /// it shows the same directory `dir`, then set the status.
    fn after_fs_op(
        &mut self,
        idx: usize,
        dir: &std::path::Path,
        focus: Option<impl AsRef<OsStr>>,
        status: String,
    ) {
        let same_source = self.panels[idx].location.vfs().source_key()
            == self.panels[1 - idx].location.vfs().source_key();
        if same_source
            && (crate::platform::same_dir(&self.panels[1 - idx].cwd, dir)
                || self.panels[1 - idx].is_list())
        {
            self.reload_after_op(1 - idx, None);
        }
        self.reload_after_op(idx, focus.map(|f| f.as_ref().to_os_string()));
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
        // (what another picture on this thread noted is not of this one)
        crate::spots::take();
        self.draw_all(frame);
        let now = (self.mono)();
        self.mouse.spots = crate::spots::take().following(&self.mouse.spots, now);
        self.draw_chosen(frame);
        self.mouse.moved = false;
    }

    fn draw_all(&mut self, frame: &mut Frame) {
        self.settle_splash();
        self.term_width = frame.area().width;
        self.term_height = frame.area().height;
        if self.box_is_open() {
            return self.draw_box(frame);
        }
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
        let fkeys = self
            .hint_fkeys()
            .unwrap_or_else(|| ui::fkey_bar(&self.settings.keymap, bar_ctx));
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
        let loading = quick && self.active_panel().loading_visible();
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
        let spared = self.esc_hint();
        let status_text = self.status_with_notice(spared.as_deref().or(self.status.as_deref()));
        let status_view = status_text.clone().or_else(|| self.leader_status_hint());
        let held_in_diff = (self.compare.is_some() && self.git.is_some())
            .then(|| self.status_with_notice(None))
            .flatten();
        let jump_preview = if self.jump.is_some() && quick {
            preview_view.clone()
        } else {
            None
        };
        let themes = [self.panel_theme(0), self.panel_theme(1)];
        let third_w = self.third_width_now();
        let third_rows = if third_w > 0 {
            self.third_commands()
        } else {
            Vec::new()
        };
        let update_mark = self.update_mark();
        let favorites = self.favorites.marks();
        let view = View {
            panels: [&self.panels[0], &self.panels[1]],
            active: self.active,
            status: status_view.as_deref(),
            shell: &self.shell,
            assoc: &self.settings.assoc,
            os: std::env::consts::OS,
            mode: self.mode,
            preview: preview_view,
            quick,
            rule: Rule {
                threshold: self.settings.ui.single_panel_width,
                user: self.panel_count,
            },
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
            update: update_mark.as_deref(),
            icons: self.icons_on,
            columns: [
                self.settings.columns.get(self.panels[0].col_set),
                self.settings.columns.get(self.panels[1].col_set),
            ],
            favorites: Some(&favorites),
            third: (third_w > 0).then_some(ui::ThirdView {
                width: third_w,
                commands_only: quick || self.third_remote(),
                commands: &third_rows,
            }),
        };
        let feed = self.search_feed_keys();
        let leader_key = self.leader_hint_key(Context::Search);
        let follow_full = self.follow_full();
        let follow_rect =
            (self.follow.is_some() && !follow_full && !(self.no_side() && self.follow_makes_way()))
                .then(|| ui::follow_area(self.mode, frame.area(), self.active));
        // the box and the leading space are not for the hint
        let follow_width = follow_rect.unwrap_or(frame.area()).width.saturating_sub(3);
        let follow_hint = if self.follow_takes_keys() {
            follow_view::hint(&self.settings.keymap, follow_width.into(), false)
        } else {
            let to = crate::i18n::t("로그로", "to the log");
            self.side_hint(Context::Follow, to, follow_width.into())
        };
        // a job's question is not seen under a full screen pane otherwise
        let follow_hint = match (&notice, follow_full) {
            (Some(n), true) => format!("{n} · {follow_hint}"),
            _ => follow_hint,
        };
        let window = self.tool_window();
        let window_full = self.tool_full();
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
                (true, _) if tree.search_fuzzy() => {
                    crate::tree::HintMode::Fuzzy(tree.search_scope())
                }
                (true, _) => crate::tree::HintMode::Search(tree.search_scope()),
                (false, Some(n)) => crate::tree::HintMode::Walking(n),
                (false, None) => crate::tree::HintMode::Idle,
            };
            let hint = crate::tree::hint(&self.settings.keymap, mode, frame.area().width);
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
                // a fuzzy query of only `!` words looks for nothing yet
                let idle = tree.search_fuzzy() && !tree.search_effective();
                let mut count = crate::tree::search_count_mode(
                    scope,
                    tree.search_fuzzy(),
                    tree.search_query().is_empty() || idle,
                    pos,
                    total,
                    find,
                );
                if let Some(n) = walking {
                    let progress = crate::tr!("펼치는 중 {n}개", "expanding {n}");
                    count = format!("{count} · {progress}");
                }
                let queried = !tree.search_query().is_empty();
                let over = self.tree_find.as_ref().map_or(0, |f| f.matched);
                if idle && queried {
                    footer.note = Some(crate::tree::fuzzy_blank_note());
                } else if tree.search_fuzzy()
                    && scope == crate::tree::Scope::All
                    && over > self.tree_find_cap
                {
                    // the best ones are kept: not "the first"
                    footer.note = Some(crate::tree::fuzzy_cap_note(self.tree_find_cap, over));
                } else if self.tree_find.as_ref().is_some_and(|f| f.capped) {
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
                    searching: find.searching,
                });
            }
            tree.favorites = favorites.clone();
            crate::tree::render(frame, tree, &self.theme, &hint, self.icons_on, &footer);
        } else if let Some(scr) = self.screen.as_mut().filter(|s| !s.is_modal()) {
            screen::render(frame, scr, &self.theme);
        } else if let Some(v) = self.viewer.as_mut() {
            let hint = &viewer_hint;
            v.log_colours = self.settings.log_colors;
            viewer::render(frame, v, &self.theme, hint);
        } else if let Some(sv) = self.search.as_mut() {
            let menu = leader_key
                .map(|c| crate::tr!("{c} 메뉴 · ", "{c} menu · "))
                .unwrap_or_default();
            let hint = crate::tr!(
                "Enter 보기/이동 · {feed} 패널로 · {menu}F4 편집 · Esc 닫기 · Alt+O 폴더 · Alt+Q 미리보기 · Alt+R 정규식 · Alt+C 대소문자",
                "Enter view/go · {feed} to panel · {menu}F4 edit · Esc close · Alt+O folder · Alt+Q preview · Alt+R regex · Alt+C case"
            );
            // a message set here (an editor that cannot start) shows too
            let hint = match status_text.as_ref() {
                Some(msg) => format!("{} · {hint}", crate::search_view::clean(msg)),
                None => hint.to_string(),
            };
            crate::search_view::render(frame, sv, &self.theme, &hint);
        } else if let Some(jv) = self.jump.as_mut() {
            let hint = crate::jump_view::hint_line(
                self.status.as_deref(),
                notice.as_deref(),
                frame.area().width.into(),
            );
            crate::jump_view::render(frame, jv, &self.theme, &hint, jump_preview);
        } else if let Some(cv) = self.compare.as_mut() {
            // over the Git window it is a view inside it
            let hint = if self.git.is_some() {
                crate::i18n::t(
                    "↑↓ 스크롤 · n/p 다음·이전 차이 · e 같은 줄 숨김 · Esc 위로",
                    "↑↓ scroll · n/p next·prev diff · e hide equal · Esc up",
                )
            } else {
                crate::i18n::t(
                    "↑↓ 스크롤 · n/p 다음·이전 차이 · e 같은 줄 숨김 · Esc 닫기",
                    "↑↓ scroll · n/p next·prev diff · e hide equal · Esc close",
                )
            };
            // the way to the jobs, half gone: what it waits for; else what
            // waits for the user, as the window itself would say
            let waits = self.tool_lead.and(self.status.as_deref());
            let waits = waits.or(held_in_diff.as_deref());
            crate::compare_view::render(frame, cv, &self.theme, waits.unwrap_or(hint));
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
        } else if self.cleanup.is_some() {
            self.draw_cleanup(frame, status_text.as_deref());
        } else if let Some(form) = self.rename.as_mut() {
            crate::rename_view::render(frame, form, &self.theme);
        } else if let (true, Some(pane)) = (follow_full, self.follow.as_mut()) {
            pane.colours = self.settings.log_colors;
            follow_view::render(frame, frame.area(), pane, &self.theme, &follow_hint);
        } else if let Some(kind) = window.filter(|_| window_full) {
            self.draw_tool_window(frame, kind, &notice);
        } else if self.shell_full() {
            let said = notice.clone().or_else(|| self.status.clone());
            self.draw_shell(frame, frame.area(), said.as_deref());
            if let Some(kind) = window {
                self.draw_tool_window(frame, kind, &notice);
            }
        } else {
            let host = self.host.as_ref().filter(|_| self.settings.ui.show_host);
            ui::draw_hosted(frame, &view, host, &self.owners);
            if let (Some(rect), Some(pane)) = (follow_rect, self.follow.as_mut()) {
                pane.colours = self.settings.log_colors;
                ui::cover_side(self.mode, frame.area(), self.active);
                follow_view::render(frame, rect, pane, &self.theme, &follow_hint);
                let name = pane.path.file_name().map_or_else(String::new, |n| {
                    crate::compare_view::sanitize(&n.to_string_lossy())
                });
                ui::draw_follow_path(frame, self.mode, self.active, &name, &self.theme);
            }
            if self.shell_shown() && !self.no_side() {
                ui::cover_side(self.mode, frame.area(), self.active);
                self.draw_shell(frame, frame.area(), None);
                let label = crate::i18n::t("셸", "Shell");
                let name = self.shell_name();
                ui::draw_side_path(frame, self.mode, self.active, label, &name, &self.theme);
            }
            if window.is_none() && self.monitor_beside() {
                self.draw_monitor_beside(frame);
            }
            // over both panels (the monitor: beside the active one)
            if let Some(kind) = window.filter(|_| !window_full) {
                self.draw_tool_window(frame, kind, &notice);
            }
        }
        // (what is drawn over it later may have a field of its own)
        let typed = self.takes_text();
        ui::show_caret(frame, typed);
        if let Some(open) = &self.menu {
            menu::render(frame, frame.area(), &open.menu, &self.theme);
        }
        if let Some(scr) = self.screen.as_mut().filter(|s| s.is_modal()) {
            screen::render_modal(frame, scr, &self.theme);
        }
        if let Some(dv) = self.dir_jump.as_mut() {
            let hint = crate::dirjump_view::hint_line(
                dv.on_list,
                self.status.as_deref(),
                notice.as_deref(),
                crate::dirjump_view::popup_width(frame.area().width),
            );
            crate::dirjump_view::render(frame, dv, &self.theme, &hint);
        }
        if self.job_list.is_some() {
            let cur = self.list_row();
            // what the popup has room for was seen
            let room = usize::from(frame.area().height.saturating_sub(4)).max(cur + 1);
            let beside = self.beside();
            // what runs beside the queue is drawn above the finished jobs
            self.queue.mark_seen(room.saturating_sub(beside.len()));
            menu::render(
                frame,
                frame.area(),
                &tasks::list_menu(&self.queue, &beside, cur),
                &self.theme,
            );
        }
        if let Some(form) = &self.server_ui.form {
            crate::server_form::render(frame, form, &self.theme);
        }
        if let (Some(form), Some(pane)) = (&self.cron_form, &self.cron) {
            crate::cron_view::render_form(frame, form, pane, &self.theme);
        }
        if let Some(open) = self.git_write.form.as_mut() {
            crate::git_forms::render(frame, &mut open.form, &self.theme);
        }
        let alias_menu = self.leader_hint_key(Context::Aliases);
        if let Some(v) = self.alias_view.as_mut() {
            let mut keys = crate::alias_view::Keys::of(&self.settings.keymap);
            keys.menu = alias_menu.map(String::from).unwrap_or_default();
            crate::alias_view::render(frame, v, &self.aliases, &self.theme, &keys);
        }
        if let Some(p) = self.props.open.as_mut() {
            crate::props_view::render(frame, p, &self.theme);
        }
        if let Some(p) = self.palette.as_mut() {
            let keys = crate::i18n::t("Enter 실행 · Esc 닫기", "Enter run · Esc close");
            // the popup is at most 76 wide
            let width = usize::from(frame.area().width.min(76));
            let hint = crate::jump_view::hint_line_with(
                keys,
                keys,
                self.status.as_deref(),
                notice.as_deref(),
                width,
            );
            crate::palette::render(frame, p, &self.theme, &hint);
        }
        self.draw_completion(frame);
        self.draw_job_window(frame);
        ui::show_caret(frame, typed);
        if let Some((dlg, _)) = &self.dialog {
            dialog::render_themed(frame, frame.area(), dlg, &self.theme);
            ui::show_caret(frame, typed);
        }
        self.draw_fail_box(frame);
        self.draw_hints(frame);
        self.draw_leader(frame);
        self.draw_hangul_notice(frame);
        ui::show_caret(frame, false);
        if let Some(state) = self.splash.as_mut() {
            state.stamp((self.clock)());
            let palette = crate::splash::Palette::dos(self.truecolor);
            let area = frame.area();
            let (lang, version, url) = (crate::i18n::lang(), crate::VERSION, crate::splash::URL);
            // too small to show: nothing to see, so nothing to close either
            if !crate::splash::render(frame, area, lang, version, url, &palette) {
                self.splash = None;
            }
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

/// What is added to a job's end when the deletes and moves waiting behind it
/// were held.
fn held_note(n: usize) -> String {
    crate::tr!(
        " · 기다리던 작업 {n}개는 앞 작업이 끝나지 않아 실행하지 않음",
        " · {n} waiting jobs not run: the job before them did not finish"
    )
}

#[cfg(test)]
mod job_summary_tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};

    #[test]
    fn a_job_that_may_not_be_on_the_disk_is_not_done_nor_quiet() {
        for outcome in [OpOutcome::Done, OpOutcome::Cancelled] {
            let report = OpReport {
                outcome,
                copied: 1,
                not_on_disk: true,
                ..OpReport::failed("")
            };
            // what is queued on the same files waits
            let end = ending(true, false, &[PathBuf::from("a b")], &report);
            assert!(end.state != tasks::State::Done, "{:?}", report.outcome);
            assert_eq!(end.hold, [PathBuf::from("a b")]);
            // the box that follows the job window says it
            let status = with_lang(Lang::En, || job_summary(JobKind::Copy, &report));
            let failure = with_lang(Lang::En, || {
                fail_glue::job_failure(JobKind::Copy, "Copy", &report, &status)
            });
            let failure = failure.expect("a box");
            assert!(
                format!("{failure:?}").contains("may not be on the disk"),
                "{failure:?}"
            );
            let (lines, clean) = with_lang(Lang::En, || quit_report(&report, JobKind::Copy));
            assert!(!clean);
            assert!(
                lines.iter().any(|l| l.contains("may not be on the disk")),
                "{lines:?}"
            );
        }
    }

    #[test]
    fn a_job_that_could_not_flush_does_not_say_it_copied() {
        for outcome in [
            OpOutcome::Done,
            OpOutcome::Cancelled,
            OpOutcome::Failed("disk gone".into()),
        ] {
            let report = OpReport {
                outcome: outcome.clone(),
                copied: 3,
                not_on_disk: true,
                ..OpReport::failed("")
            };
            for kind in [JobKind::Copy, JobKind::Move] {
                let (ko, en) = (
                    with_lang(Lang::Ko, || job_summary(kind, &report)),
                    with_lang(Lang::En, || job_summary(kind, &report)),
                );
                if outcome == OpOutcome::Cancelled {
                    // first that it was cancelled, then the doubt
                    assert!(
                        ko.starts_with("취소됨") && ko.contains("디스크에 없을 수 있음"),
                        "{ko}"
                    );
                    assert!(
                        en.starts_with("Cancelled") && en.contains("may not be on the disk"),
                        "{en}"
                    );
                } else {
                    assert!(ko.starts_with("디스크에 없을 수 있음"), "{ko}");
                    assert!(en.starts_with("May not be on the disk"), "{en}");
                }
                if let OpOutcome::Failed(why) = &outcome {
                    assert!(ko.contains(why) && en.contains(why), "{ko} / {en}");
                }
            }
        }
    }
}

/// Status-bar text for a finished copy/move job.
fn job_summary(kind: JobKind, report: &OpReport) -> String {
    let n = report.copied;
    let mut status = match &report.outcome {
        // never "copied N" for what a power cut or a pulled drive could undo
        OpOutcome::Cancelled if report.not_on_disk => crate::tr!(
            "취소됨, 복사한 것이 디스크에 없을 수 있음 (처리 {n}개)",
            "Cancelled; what was copied may not be on the disk yet ({n} done)"
        ),
        outcome if report.not_on_disk => {
            let mut s = crate::tr!(
                "디스크에 없을 수 있음 (처리 {n}개)",
                "May not be on the disk ({n} done)"
            );
            if let OpOutcome::Failed(why) = outcome
                && !why.is_empty()
            {
                s.push_str(": ");
                s.push_str(why);
            }
            s
        }
        OpOutcome::Done => {
            let mut s = match kind {
                JobKind::Copy => crate::tr!("복사 완료: {n}개", "Copied {n} items"),
                JobKind::Move => crate::tr!("이동 완료: {n}개", "Moved {n} items"),
                JobKind::Delete => String::new(),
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

/// The status line after a permanent delete job ended ([`crate::job::delete_counts`]).
fn delete_summary(report: &OpReport) -> String {
    let mut s = delete_summary_core(report);
    if report.partial > 0 {
        s.push_str(&crate::tr!(
            " · 일부만 지워진 폴더 {}개",
            " · {} folders partly deleted",
            report.partial
        ));
    }
    s
}

fn delete_summary_core(report: &OpReport) -> String {
    let (ok, failed, left) = crate::job::delete_counts(report);
    // the first reason is enough here; every one is in `report.warnings`
    let first: String = report
        .warnings
        .first()
        .map(|w| w.chars().take(80).collect())
        .unwrap_or_default();
    if let OpOutcome::Failed(why) = &report.outcome {
        // the worker stopped without a count: do not read it as "0 deleted"
        return crate::tr!(
            "영구 삭제 중단됨: {why} · 일부 항목은 이미 지워졌을 수 있음",
            "Permanent delete stopped: {why} · some items may already be deleted"
        );
    }
    if report.outcome == OpOutcome::Cancelled {
        let mut s = if ok == 0 {
            crate::tr!("취소됨: 삭제 0개", "Cancelled: 0 deleted")
        } else {
            crate::tr!("취소됨: {ok}개 삭제", "Cancelled: {ok} deleted")
        };
        if failed > 0 {
            s.push_str(&crate::tr!(", 실패 {failed}개", ", {failed} failed"));
        }
        s.push_str(&crate::tr!(", 남은 {left}개", ", {left} left"));
        if ok > 0 {
            s.push_str(crate::i18n::t(" (되돌릴 수 없음)", " (cannot be undone)"));
        }
        if failed > 0 {
            s.push_str(&format!(": {first}"));
        }
        return s;
    }
    match (ok, failed) {
        (_, 0) => crate::tr!(
            "영구 삭제: {ok}개 (되돌릴 수 없음)",
            "Deleted permanently: {ok} items (cannot be undone)"
        ),
        (0, n) => crate::tr!(
            "영구 삭제 실패 {n}개: {first}",
            "Permanent delete failed for {n}: {first}"
        ),
        (_, n) => crate::tr!(
            "영구 삭제: {ok}개, 실패 {n}개: {first}",
            "Deleted permanently: {ok} items, {n} failed: {first}"
        ),
    }
}

/// The lines of the Shift+F8 question: up to five names (folders end in
/// `/`, links say so), how many more, what the folders and links mean, and
/// that it cannot be undone.
/// What the worker that records the targets of a permanent delete sends.
struct PermRecords {
    rx: Receiver<Vec<(Option<crate::permdel::Record>, Option<Listed>)>>,
    /// What the panel's listing said about each target when the dialog opened.
    listed: Vec<Listed>,
    /// The records are in the dialog's targets (or will never come).
    done: bool,
}

/// What a listing (or a fresh look at the disk) says about an item.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Listed {
    kind: PermKind,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

impl Listed {
    /// What the disk says about `path` now, without following a link.
    fn of_disk(path: &Path) -> Option<Listed> {
        // spelled exactly: a plain `foo.` would be read as `foo`
        let m = std::fs::symlink_metadata(crate::permdel::exact(path).ok()?).ok()?;
        Some(Listed {
            kind: PermKind::of_meta(&m),
            size: m.len(),
            modified: m.modified().ok(),
        })
    }

    /// The listing the user saw no longer describes the item: another kind,
    /// another size (files) or another modification time (files, folders)
    /// where both are known. A link is only compared by kind.
    fn differs_from(&self, now: &Listed) -> bool {
        if self.kind != now.kind {
            return true;
        }
        let time_differs = matches!((self.modified, now.modified), (Some(a), Some(b)) if a != b);
        match self.kind {
            PermKind::File => self.size != now.size || time_differs,
            PermKind::Dir => time_differs,
            PermKind::Link => false,
        }
    }
}

fn perm_checking_msg() -> String {
    crate::tr!(
        "대상 확인 중… 잠시 뒤에 다시 누르세요",
        "Checking the items… press again in a moment"
    )
}

impl App {
    /// Whether the identities of the permanent-delete dialog are in: Delete
    /// is not accepted before.
    fn perm_ready(&self) -> bool {
        self.perm_records.as_ref().is_some_and(|p| p.done)
    }

    /// Take the identity of every target on a worker thread (the UI thread
    /// does no disk reads). A new dialog replaces the receiver of the old
    /// one, so a late answer has nowhere to go.
    fn start_perm_records(&mut self, targets: &[PermTarget], listed: Vec<Listed>) {
        let paths: Vec<PathBuf> = targets.iter().map(|t| t.path.clone()).collect();
        let hook = self.perm_record_hook.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            if let Some(h) = hook {
                h();
            }
            let probe = crate::permdel::Probe::real();
            let records: Vec<_> = paths
                .iter()
                .map(|p| {
                    (
                        crate::permdel::record_of(p, &probe).ok(),
                        Listed::of_disk(p),
                    )
                })
                .collect();
            let _ = tx.send(records);
        });
        self.perm_records = Some(PermRecords {
            rx,
            listed,
            done: false,
        });
    }

    /// Put the records that came in into the open dialog's targets. An item
    /// that could not be looked at gets none and is refused when deleting.
    fn tick_perm_records(&mut self) -> bool {
        if self
            .under_quit
            .as_ref()
            .is_some_and(|u| matches!(u.dialog, Some((_, PendingAction::DeletePermanent { .. }))))
        {
            return false; // the dialog may come back: they wait for it
        }
        let Some(pr) = self.perm_records.as_mut() else {
            return false;
        };
        if !matches!(
            &self.dialog,
            Some((_, PendingAction::DeletePermanent { .. }))
        ) {
            self.perm_records = None; // the dialog is gone
            return false;
        }
        if pr.done {
            return false;
        }
        let records = match pr.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Vec::new(), // the worker died
        };
        pr.done = true;
        let listed = pr.listed.clone();
        if let Some((_, PendingAction::DeletePermanent { targets, .. })) = self.dialog.as_mut() {
            for ((t, (rec, now)), was) in targets.iter_mut().zip(records).zip(&listed) {
                t.record = rec;
                // the records are of what is on the disk now; the user chose
                // from the listing: they must be the same thing
                t.listing_stale = now.is_some_and(|n| was.differs_from(&n));
            }
        }
        if self.status.as_deref() == Some(perm_checking_msg().as_str()) {
            self.status = None;
        }
        true
    }
}

/// The first line of the permanent-delete questions of the remote panel and
/// the trash view: the total, then that it cannot be undone.
fn permanent_head(n: usize) -> String {
    crate::tr!(
        "{n}개를 영구 삭제합니다 · 되돌릴 수 없습니다",
        "{n} item(s) will be permanently deleted · cannot be undone"
    )
}

fn permanent_delete_lines(targets: &[PermTarget]) -> Vec<String> {
    // the warning first with the total (a short terminal drops lines from
    // the end, and the user must always see how many), then the names, then
    // what is special about the selection
    let mut lines = vec![crate::tr!(
        "{}개를 영구 삭제합니다 · 휴지통을 거치지 않아 되돌릴 수 없습니다",
        "{} item(s) will be permanently deleted · skips the trash, cannot be undone",
        targets.len()
    )];
    lines.extend(targets.iter().take(5).map(|t| {
        let name = t
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match t.kind {
            PermKind::Dir => format!("{name}/"),
            PermKind::Link => crate::tr!("{name} (링크)", "{name} (link)"),
            PermKind::File => name,
        }
    }));
    if targets.len() > 5 {
        lines.push(crate::tr!("외 {}개", "and {} more", targets.len() - 5));
    }
    let count = |k: PermKind| targets.iter().filter(|t| t.kind == k).count();
    let dirs = count(PermKind::Dir);
    if dirs > 0 {
        lines.push(crate::tr!(
            "폴더 {dirs}개 포함 (안의 파일도 모두 지워짐)",
            "{dirs} folders included (everything inside goes too)"
        ));
    }
    let links = count(PermKind::Link);
    if links > 0 {
        lines.push(crate::tr!(
            "링크 {links}개 (링크만 지우고 대상은 그대로)",
            "{links} links (only the link goes, not its target)"
        ));
    }
    lines
}

mod box_glue;
mod cleanup_glue;
mod complete_glue;
mod docker_glue;
mod fail_glue;
mod faillog_glue;
mod fav_glue;
mod fetch_glue;
mod finder_glue;
mod goto_glue;
mod hangul_glue;
mod jobwin_glue;
mod quit_glue;
/// How long an upload is waited for once hdir was ended by force (HDIR-337).
const FORCED_UPLOAD_WAIT: Duration = Duration::from_secs(10);
use crate::fail_box::Failure;
use fail_glue::pack_failed_title;
use hangul_glue::HangulNotice;
mod cron_glue;
mod git_glue;
mod git_write_glue;
mod hint_glue;
mod leader_glue;
mod location_glue;
mod monitor_glue;
mod mouse_glue;
mod packages_glue;
mod server_glue;
mod services_glue;
mod shell_glue;
mod start_glue;
mod sudoedit_glue;
mod toolwin_glue;
mod update_glue;
mod work;

#[cfg(test)]
mod tests;
