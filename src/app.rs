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
    Take,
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
use crate::env_view::{EnvForm, EnvPane};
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

/// The files that are not whole in an archive, for the end of its message;
/// nothing when there are none.
fn changed_note(changed: &crate::archive_io::ChangedFiles) -> String {
    let first = crate::compare_view::sanitize(&changed.first);
    match changed.count {
        0 => String::new(),
        1 => crate::tr!(
            ", 읽는 동안 바뀐 파일 1개 ({first})",
            ", 1 file changed while it was read ({first})"
        ),
        n => crate::tr!(
            ", 읽는 동안 바뀐 파일 {n}개 ({first} 외)",
            ", {n} files changed while they were read ({first} and others)"
        ),
    }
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
            let skipped = match report.skipped {
                0 => String::new(),
                n => crate::tr!(", 건너뜀 {n}개", ", skipped {n}"),
            };
            let changed = changed_note(&report.changed);
            let whole = skipped.is_empty() && changed.is_empty();
            if let Some(why) = report.unsure {
                let m = crate::tr!(
                    "압축 파일은 만들었지만 아직 디스크에 없을 수 있음: {name} ({why}{skipped}){changed}",
                    "The archive is there but may not be on the disk yet: {name} ({why}{skipped}){changed}"
                );
                (tasks::State::Partial, m)
            } else {
                let m = crate::tr!(
                    "압축 완료: {name} ({size}, {entries}개{skipped}){changed}",
                    "Created archive: {name} ({size}, {entries} items{skipped}){changed}"
                );
                let state = if whole {
                    tasks::State::Done
                } else {
                    tasks::State::Partial
                };
                (state, m)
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
    /// Delete a wiki page (exact target captured when the confirmation opened).
    WikiDelete(Box<wiki_glue::WikiDeleteTarget>),
    /// The window a theme is pasted into, with what has come so far.
    ThemePaste(Box<theme_paste_glue::ThemePaste>),
    /// The panel shell and what runs in it are ended.
    EndShell,
    /// The cleanup view: these go to the trash, each checked again first.
    CleanupTrash {
        items: Vec<crate::cleanup::Candidate>,
    },
    /// Run the commands that install a newer hdir.
    Update(update_glue::Way),
    /// The window that tells of a new version by itself: the commands (none
    /// where they cannot run from here), later, or never.
    NewVersion(update_glue::NewVersion),
    /// Whether this computer is to be in the offline mode (HDIR-491).
    OfflineMode(update_glue::Unasked),
    /// What is new after an update: read, nothing to do.
    News(update_glue::Unasked),
    /// The window that tells that Downloads, the trash or the disk is full
    /// (HDIR-528).
    Space(space_glue::SpaceAsk),
    /// Run the commands that change packages (HDIR-340).
    Packages(Box<packages_glue::PackagesJob>),
    /// The folder to unpack `archives` into (one), or below (several).
    /// `base` is what is typed against, `suggested` the value shown.
    Unpack {
        archives: Vec<PathBuf>,
        base: PathBuf,
        suggested: PathBuf,
    },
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
    /// The name to find on the whole computer.
    FindComputer,
    /// Ctrl+G: the path to go to.
    GoToPath,
    /// A number or a colour for the settings window.
    Setting(crate::setting_text::Key),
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
    /// A permanent delete lacked rights: run `exe` under sudo for these
    /// (HDIR-429).
    SudoDelete {
        exe: PathBuf,
        targets: Vec<PermTarget>,
    },
    /// End a process listed by the monitor (a bare Enter cancels).
    KillProcess {
        pid: u32,
        name: String,
    },
    /// The delete of a crontab job, to be answered.
    CronDelete(Box<crate::cron_view::Change>),
    EnvDelete(Box<crate::env_view::Change>),
    EnvSync(Box<crate::env_view::Change>),
    /// A profile into the place of `.env` (HDIR-442).
    EnvSwitch(Box<crate::env_profile::Job>),
    /// A variable of the `.env` comparison into the other file (HDIR-441).
    EnvMove(Box<crate::env_view::Change>),
    EnvGitignore {
        repo_top: PathBuf,
        rel: PathBuf,
    },
    EnvPermissions {
        path: PathBuf,
        mode: u32,
    },
    /// Run the recipe that the window shows.
    RecipeStart,
    /// End the step of the recipe that runs.
    RecipeEnd,
    /// Let `sudo` of a recipe have the terminal.
    RecipeSudo(update_glue::Unasked),
    /// The question of a step of the recipe that runs.
    RecipeConfirm(Option<update_glue::Unasked>),
    /// May the recipes of a folder run? Its file is in the window.
    RecipeAllow,
    FailLogClear(crate::failure_log::Snapshot),
    FailLogRemove(Box<crate::failure_log::Entry>),
    /// Throw away the journal as it was read.
    JournalClear(crate::record_file::Snapshot),
    /// Remove one record of the journal, by its id.
    JournalRemove(String),
    /// Undo what the preview showed of a record.
    JournalUndo(Box<journal_undo_glue::Ask>),
    /// Allow the plugin with these files to run.
    PluginRun {
        serial: u64,
        dir: PathBuf,
        print: String,
    },
    /// Run an action of a plugin.
    PluginAct(Box<plugin_action_glue::Pending>),
    /// Install this plugin of the registry.
    PluginInstall(Box<crate::plugin::catalog::Row>),
    /// Remove this plugin.
    PluginRemove(Box<crate::plugin::install::Removal>),
    /// The same with the data of the plugin of this name, which was chosen in
    /// that question.
    PluginRemoveData(String),
    /// Update this plugin though files of it were changed.
    PluginOverwrite(Box<crate::plugin::catalog::Confirmed>),
    /// Stop the running action of a plugin with this number.
    PluginStop(u64),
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
    /// The address of a repository that is to go into this folder.
    GitCloneFrom {
        into: PathBuf,
    },
    /// The name of its folder.
    GitCloneTo {
        address: String,
        into: PathBuf,
    },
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
    /// Copy or move what was dropped into the active panel's folder.
    Dropped {
        files: Vec<(PathBuf, SrcKind)>,
        /// The panels when it opened.
        at: PanelsAt,
        /// It opens by itself: until then a key was meant for something else.
        ready: Instant,
    },
    /// "Cancel every job and quit?" of the job window (HDIR-337).
    CancelAllQuit {
        cd: Leaving,
        ctx: Context,
    },
    /// "Really quit?"; `cd` = the shell follows the active panel when it
    /// ends (the key that opened the question decides, a second quit key
    /// overrides it). `ctx` is the keymap table the question was opened from
    /// (Panel or Trash): a second quit key is looked up there. It is the one
    /// quit question: jobs, tasks and uploads are named in its text.
    Quit {
        cd: Leaving,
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
        /// A failure came after the login had gone through.
        logged_in: bool,
    },
}

/// What an open F9 menu is choosing.
#[derive(Debug, Clone, PartialEq)]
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
    /// Where a container comes from (`o` in the Docker window), parallel to
    /// the menu items.
    DockerPlaces(Vec<crate::docker_places::Place>),
    /// Favorites or recent folders that hdir has on the server of the panel.
    ServerPlaces(server_home_glue::ServerPlaces),
    /// The values of a setting, parallel to the menu items; `None`: back to
    /// the default.
    Setting(crate::setting_text::Key, Vec<Option<toml::Value>>),
    /// How the active panel is sorted: [`crate::panel::SortKey::ALL`].
    Sort,
    /// Alt+W: copy path format & separator choices.
    CopyPath(Vec<(crate::clipboard::PathFormat, crate::clipboard::JoinSep)>),
    /// What can be done with the entry under the cursor.
    Context(context_menu_glue::ContextMenu),
    /// Alt+F1/F2 location picker for `panel`; `rows` are parallel to the
    /// menu items, `query` is what was typed to narrow them.
    Location {
        panel: usize,
        query: String,
        rows: Vec<crate::locations::Row>,
    },
    /// `u` / Alt+F1/F2 drive picker inside the directory tree (drives only, no servers).
    TreeDrives {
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

/// A worker's verdict on the two folders of the pair request `id`.
type PairAnswer = (u64, bool, bool);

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

/// Expand-all, whole-disk-search and file-search (Alt+F7) workers alive at
/// once, abandoned ones (stuck in a read of a dead mount) included: further
/// `*` is refused, and a file search waits, until one is gone.
const TREE_WALKERS: usize = 2;

/// Saves visit changes into a config folder; `Err` is why it could not.
pub type VisitCommit =
    Arc<dyn Fn(&Path, &[crate::frecency::Change]) -> Result<(), String> + Send + Sync>;

/// Runs a job on a new thread of its own.
pub type ZoxSpawn = fn(Box<dyn FnOnce() + Send>) -> std::io::Result<()>;

/// The most unsaved visit changes kept while writing keeps failing.
const VISIT_CARRY_MAX: usize = 500;

/// A folder a panel shows and since when (unix seconds).
#[derive(Debug, Clone)]
struct VisitWatch {
    path: PathBuf,
    since: u64,
    counted: bool,
}

/// The open popup menu.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenMenu {
    pub menu: Menu,
    kind: MenuKind,
}

impl OpenMenu {
    fn filters_by_typing(&self) -> bool {
        matches!(
            self.kind,
            MenuKind::Location { .. } | MenuKind::TreeDrives { .. }
        )
    }
}

/// The program chooser's title and its line for the system's own choice.
fn choose_program_title() -> &'static str {
    crate::i18n::t("연결 프로그램 선택", "Choose program")
}

fn system_choice() -> String {
    crate::i18n::t("시스템 기본 프로그램", "System default program").into()
}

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
    temp: Option<crate::temp_copy::Folder>,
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
    /// The local copy is not closed to others.
    open_copy: bool,
    /// The worker writes nothing until it is told so here: the job that runs
    /// still reads the file. See [`Upload::go_on`].
    hold: Option<mpsc::Sender<()>>,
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
    /// The status line for an exit code that is not 0 (none: the code).
    failed: Option<String>,
    /// How many items it deletes for good (`sudo` delete).
    deletes: Option<usize>,
    /// A step of a deploy recipe, which waits for as long as this lives.
    recipe: Option<Arc<()>>,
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
    /// The Enter was part of a paste: it starts no program.
    pasted: bool,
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
    pub is_symlink: bool,
}

impl PartialEq for PreviewTarget {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
            && self.is_symlink == other.is_symlink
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

/// Is this preview what stands for content that is not downloaded?
fn is_away_note(p: &Preview) -> bool {
    matches!(p, Preview::Info(m) if [false, true]
        .iter()
        .any(|&dir| *m == crate::cloud::not_downloaded_note(dir)))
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
    /// The same for the read-ahead, which goes on when the cursor moves onto
    /// its file.
    ahead_cancel: Arc<std::sync::atomic::AtomicBool>,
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
            ahead_cancel: Arc::default(),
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

    /// Drop the read-ahead, unless it is reading the file of `wanted`.
    fn drop_read_ahead(&mut self, wanted: Option<&CacheKey>) {
        let now = self.now();
        if !wanted.is_some_and(|k| self.preloader.reading(k, now)) {
            self.ahead_cancel
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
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
    /// An edit of hdir's own config.toml: the settings are read again after it.
    pub config: Option<ConfigEdit>,
}

/// What [`EditJob`] knows of an edit of hdir's config.toml.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEdit {
    /// The config folder.
    pub dir: PathBuf,
    /// No file was there when the edit was asked for: it is made as the
    /// editor starts.
    pub create: bool,
    /// It is `recipes.toml` beside it: the settings stay as they are.
    pub recipes: bool,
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

/// Is a key the one before it, held on?
#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyHeld {
    No,
    Maybe,
    Yes,
}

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

impl BgKind {
    /// It writes the name of a theme into config.toml.
    fn saves_a_theme(&self) -> bool {
        matches!(self, BgKind::ThemeSave { .. } | BgKind::ThemeImport { .. })
    }
}

/// What a background task is doing (and what to do when it ends).
enum BgKind {
    Trash,
    Undo,
    /// A record of the journal is undone (`u` in its window).
    JournalUndo,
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
        /// Set by Esc.
        stop: Arc<AtomicBool>,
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
    /// Import a Windows Terminal JSON theme and apply it.
    ThemeImport {
        mode: Mode,
        pasted: bool,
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
            | BgKind::JournalUndo
            | BgKind::Mkdir { .. }
            | BgKind::Rename { .. }
            | BgKind::MultiRename { .. }
            | BgKind::MultiRenameIn { .. }
            | BgKind::RemoteMkdir { .. }
            | BgKind::NewFile { .. }
            | BgKind::RemoteRename { .. }
            | BgKind::RemoteDelete { .. }
            | BgKind::ThemeSave { .. }
            | BgKind::ThemeImport { .. }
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

/// The path an operation made, and on a server what is there.
type Made = Result<(PathBuf, Option<crate::journal_undo::Found>), String>;

/// `made` on the server `s`, with what is there when a record is to have it
/// (`journaled`). A failed look leaves the operation as it was. Blocking.
fn seen_there(s: &RemoteSession, journaled: bool, made: Result<PathBuf, String>) -> Made {
    made.map(|path| {
        let seen = journaled
            .then(|| crate::remote_look::one(s, &path))
            .flatten();
        (path, seen)
    })
}

enum BgResult {
    Trash(TrackedDelete),
    TrashList(TrashListing),
    OpenOsTrash(Result<(), String>),
    Settings(Box<Settings>, bool),
    /// A reload of a config that can not be read or parsed, and whether it
    /// may turn the offline mode on.
    SettingsKept(config::Unread, bool),
    ThemeSaved(Result<(), String>),
    ThemeImported(Result<(Vec<crate::theme::Theme>, String), theme_paste_glue::NoTheme>),
    /// Restore result, what is there now (for the journal), how many selected
    /// items had no known original location, plus the refreshed listing.
    TrashRestore(
        RestoreResult,
        Vec<crate::journal::Item>,
        usize,
        TrashListing,
    ),
    /// Purge result plus the refreshed listing.
    TrashPurge(PurgeReport, TrashListing),
    /// With what it took away, as the panels spell it.
    Undo(UndoApplied, Vec<PathBuf>),
    JournalUndo(Box<journal_undo_glue::Done>),
    Mkdir(std::io::Result<PathBuf>),
    /// Its new path, and what it was then.
    Rename(std::io::Result<(PathBuf, crate::mark::Marks)>),
    MultiRename(Result<crate::mark::Marks, crate::rename::BatchError>),
    RemoteMkdir(Made),
    NewFile(Made),
    RemoteRename(Made),
    RemoteDelete(Result<(), String>),
    RemoteFetch(Result<EditCopy, String>),
    /// Whether the server says the file may not be edited by this person.
    RemoteAccess(Result<bool, String>),
    RemoteCd(Result<remote_ops::Goto, String>),
    LocalGoto(Result<crate::goto::Landing, String>),
}

/// What a viewer-loading worker thread read and made of it, so that the UI
/// thread has only to show it.
struct ViewerLoaded {
    preview: Preview,
    /// Lines of the file before the first one here.
    skipped: usize,
    /// The file, or what its link leads to, is a secret `.env` file.
    env_secret: bool,
    masked: Option<crate::viewer::MaskedEnv>,
    /// A JSON or YAML file as a tree, or why it is none.
    fold: Option<Result<crate::fold_view::FoldView, String>>,
}

/// The F3 viewer's own load slot (independent of the shared [`BgTask`]).
/// Closing the viewer or starting another load drops the receiver, so a late
/// result of an abandoned load has nowhere to go.
struct ViewerLoad {
    rx: Receiver<ViewerLoaded>,
    /// Set when this load is let go of: a picture still waiting to be
    /// decoded is not decoded then.
    dropped: Arc<std::sync::atomic::AtomicBool>,
}

impl ViewerLoad {
    fn new(rx: Receiver<ViewerLoaded>) -> Self {
        Self {
            rx,
            dropped: Arc::default(),
        }
    }
}

impl Drop for ViewerLoad {
    fn drop(&mut self) {
        self.dropped
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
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
            | CompareDirs | CompareFiles | FindFiles | FindComputer | Undo | TrashView | Pack
            | ToggleExec | Chmod | Chown | MakeSymlink => Some(ArchiveBlock::ReadOnly),
            SystemMonitor | FileJump | DirJump | CommandLine | ConnectLeft | ConnectRight
            | Locations | OpenWith | Favorites | History | Tree | Hotlist1 | Hotlist2
            | Hotlist3 | Hotlist4 | Hotlist5 | Hotlist6 | Hotlist7 | Hotlist8 | Hotlist9
            | CopyPath | Checksum | CompareChecksum | OpenIde | OpenTerminal | Subshell
            | PanelShell | CopyPathMenu | Unpack => Some(ArchiveBlock::Unsupported),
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

/// The viewer that was open when the README came over it.
struct ViewerBack {
    viewer: Viewer,
    readonly: Option<ViewerReadOnly>,
    session: Option<Arc<RemoteSession>>,
    load: Option<ViewerLoad>,
}

/// Why the open viewer refuses F4 editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewerReadOnly {
    Archive,
    BundledDoc,
    PluginOutput,
}

fn bundled_doc_read_only() -> String {
    crate::i18n::t(
        "내장 문서는 편집할 수 없음",
        "Built-in document is read-only",
    )
    .into()
}

/// The viewer shows a file inside an archive or a bundled document: no editing.
fn viewer_read_only_msg(kind: ViewerReadOnly) -> String {
    match kind {
        ViewerReadOnly::Archive => archive_read_only(),
        ViewerReadOnly::BundledDoc => bundled_doc_read_only(),
        ViewerReadOnly::PluginOutput => crate::i18n::t(
            "플러그인 출력은 편집할 수 없음",
            "A plugin's output is read-only",
        )
        .into(),
    }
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

/// What Esc does to a job's question, said in the question.
fn esc_answers_later() -> String {
    crate::i18n::t("나중에 답하기(Esc)", "Esc: answer later").into()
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
    /// When an Enter chose a theme of the list, until the next key (see
    /// `app/theme_paste_glue.rs`).
    theme_chosen: Option<Instant>,
    /// The window of the failure log (`app/faillog_glue.rs`).
    pub(crate) faillog: Option<crate::fail_view::FailPane>,
    /// The window of the deploy recipes.
    pub(crate) recipes: Option<crate::recipe_view::RecipePane>,
    /// The one that runs.
    recipe: recipe_glue::State,
    /// The settings window (`app/setting_glue.rs`).
    pub(crate) setting_win: Option<crate::setting_view::SettingsPane>,
    setting_threads: Arc<std::sync::atomic::AtomicUsize>,
    /// Closed ones that are still saving a change.
    setting_left: Vec<crate::setting_view::SettingsPane>,
    /// Workers on the failure log alive, also of closed windows.
    faillog_threads: Arc<std::sync::atomic::AtomicUsize>,
    /// The window of the journal (`app/journal_glue.rs`).
    pub(crate) journal_win: Option<crate::journal_view::JournalPane>,
    /// Workers on the journal alive, also of closed windows.
    journal_threads: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) journal_log: crate::journal::Writer,
    /// What the running job and the delete on a server were confirmed to do.
    journal_job: Option<journal_glue::Plan>,
    journal_deleting: Option<journal_glue::Deleting>,
    /// What is going to the trash, looked at before it goes.
    journal_trashed_before: journal_glue::Trashed,
    /// The worker reading what `u` in the journal would undo.
    journal_preview: Option<(Receiver<journal_undo_glue::Preview>, Arc<AtomicBool>)>,
    /// The undo of a record that is running, for the job list.
    journal_run: Option<(BesideRow, finder_glue::FinderWait)>,
    /// The id of the entry the running undo took off the stack.
    undone_id: Option<String>,
    /// What ended badly, until it is read (`app/fail_glue.rs`).
    fail_box: crate::fail_box::FailBox,
    /// The Esc being handled gave up something that was waited for: no filter
    /// is cleared with it too.
    esc_spares_filter: bool,
    /// The last key, while it may still be down.
    key_down: Option<HeldAnswer>,
    /// The key being handled is the one before it, held on: told so by the
    /// terminal, or guessed (it may be a quick second one).
    key_held: KeyHeld,
    /// This key, or the one it is held on from, cleared a filter.
    key_cleared: bool,
    /// The undo that runs only answers that it cannot be done.
    undo_refused: bool,
    /// Programs that did not start, noted by the threads that start them.
    launch_failures: Arc<std::sync::Mutex<Vec<Failure>>>,
    pub(crate) failure_log: crate::failure_log::Writer,
    /// Every item the running permission change could not do.
    perm_failed: Arc<std::sync::Mutex<Vec<String>>>,
    perm_noted: Arc<crate::perm_journal::Slot>,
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
    /// When a person last did anything, also with a modifier or the mouse
    /// alone; not a focus that came back (see [`crate::idle`]).
    pub(crate) last_touch: Option<Instant>,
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
    /// Paths dropped or pasted onto a panel (`app/drop_glue.rs`).
    incoming: drop_glue::Incoming,
    page_height: usize,
    /// Computes the git badges of the folders shown, off the UI thread
    /// (`None` = nothing is computed; tests start without one).
    fetcher: Option<crate::fetcher::Fetcher<crate::gitstat::Badge>>,
    /// Quick View: the other panel's area shows the cursor entry's preview
    /// (Classic layout, this run only).
    pub quick_view: bool,
    /// `f`: the preview has the whole screen. For this run only.
    preview_full: bool,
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
    /// What else makes it part of one.
    pasted: pasted_glue::Pasted,
    /// Called by that worker before it starts (tests hold it back).
    pub perm_record_hook: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Called by the permanent delete's worker before each item (tests hold
    /// it back to look at the app while it runs).
    pub perm_delete_hook: Option<crate::job::ChunkHook>,
    /// Effective theme for the current mode (after any color-depth fallback).
    pub theme: Theme,
    /// Precomputed per-OS remote fallback themes for the current local theme,
    /// mode, and colour depth (HDIR-546).
    pub(super) remote_theme_cache: crate::theme::RemoteThemeCache,
    pub mode: Mode,
    /// Directory holding `config.toml` and `themes/`; `None` = defaults only.
    pub config_dir: Option<PathBuf>,
    /// Shared server/folder wiki index and page cache (`HDIR-496`).
    pub(crate) wiki: wiki_glue::WikiState,
    /// What of the start's files has not been read yet.
    start: start_glue::Start,
    /// Config-derived state (keymap, themes, assoc, warnings).
    pub settings: Settings,
    /// Whether the lists show file icons: the `icons` setting resolved.
    icons_on: bool,
    /// Named in front of the Classic F-key bar; none until
    /// [`App::enable_host_info`], so tests look the same on every computer.
    pub(crate) host: Option<crate::host_name::Host>,
    /// How busy it is, beside the name.
    pub(crate) top_load: crate::top_load::TopLoad,
    /// How busy the servers of the panels are, once their names stood there.
    pub(crate) server_loads: Vec<crate::server_load::ServerLoad>,
    /// See [`App::only_the_load_changed`].
    pub(crate) load_only: bool,
    /// Owner names for the bottom bar, none asked for until then either.
    pub(crate) owners: crate::host_name::Owners,
    /// Resolves the setting; the real terminal check, a stub in tests.
    icons_resolve: fn(crate::icons::IconMode) -> bool,
    /// What `auto` means when the front end knows its font (see
    /// [`App::set_auto_icons`]); `None` = ask `icons_resolve`.
    icons_auto: Option<bool>,
    /// Terminal supports 24-bit color; otherwise themes are mapped to 256.
    /// Effective 24-bit colour flag (computed by [`App::sync_truecolor`]).
    pub(crate) truecolor: bool,
    /// Startup environment detection (`theme::supports_truecolor(colorterm)`).
    env_truecolor: bool,
    /// A full-screen text page (help, key settings, warnings) over the panels.
    pub screen: Option<TextScreen>,
    /// `($VISUAL, $EDITOR)` as read at startup; tests inject values.
    pub editor_vars: (Option<String>, Option<String>),
    /// Runs the editor argv; tests may swap in a fake.
    pub editor_runner: EditorRunner,
    pending_edit: Option<EditJob>,
    /// config.toml was edited: read it again once no task runs.
    config_reread: bool,
    /// What that edit has to say, until its reload starts.
    config_note: Option<String>,
    /// The note of the reload under way, put before its answer.
    config_telling: Option<String>,
    /// The rename an undo in flight takes back, `(old, new)` path.
    undone_rename: Option<(PathBuf, PathBuf)>,
    /// The entries below the one that is being undone: the worker has them, to
    /// look at what it made anew.
    undo_older: Option<Arc<std::sync::Mutex<UndoStack>>>,
    /// What the running undo takes away ([`UndoOp::takes_away`]).
    undone_gone: (Option<String>, Vec<PathBuf>),
    /// The downloaded copy behind `pending_edit` when the file is remote.
    waiting_edit: Option<WaitingEdit>,
    waiting_wiki_edit: Option<wiki_glue::WaitingWikiEdit>,
    /// A program on a downloaded copy, waiting the same way, with its ticket.
    waiting_run: Option<(u64, RunJob)>,
    waiting_ask: Option<WaitingAsk>,
    /// Whether this is a system and a user for which `sudo` delete is
    /// offered.
    sudo_gate: sudo_delete_glue::SudoGate,
    /// The sudo delete question, waiting for the windows to close.
    sudo_delete_ask: Option<(u64, Box<crate::sudo_delete::Denied>)>,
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
    keep_temp: Vec<crate::temp_copy::Folder>,
    /// The program being started gets a copy that is not closed to others.
    open_copy: bool,
    pub preview: PreviewState,
    pub preview_runner: PreviewRunner,
    /// How the terminal shows pixels; `None`: half blocks only.
    pixels: Option<crate::picture_term::Protocol>,
    /// What places a picture stays below this: see [`App::limit_pictures`].
    picture_budget: usize,
    /// Drawn in `hdir-gui`'s window: see [`App::show_in_window`].
    in_window: bool,
    /// What hdir has on a server is read after connecting: not in tests,
    /// which count what is asked of their server.
    pub(crate) reads_server_home: bool,
    /// It was there at the last tick, for each panel.
    server_home_seen: [bool; 2],
    cell: (u32, u32),
    picture_shown: Option<crate::picture_layer::Shown>,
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
    /// The viewer shows a file inside an archive or a bundled doc: no editing.
    viewer_readonly: Option<ViewerReadOnly>,
    viewer_back: Option<Box<ViewerBack>>,
    /// The log follow pane (`tail -f`): the other panel's half, or the whole
    /// screen. Read-only, so quitting never asks because of it.
    pub follow: Option<FollowPane>,
    /// The disk usage window. It and the follow pane are never open
    /// together.
    pub du: Option<DuPane>,
    /// The system monitor window (Alt+M).
    pub monitor: Option<MonitorPane>,
    /// The remote session that owns the currently open tool window (HDIR-547),
    /// kept even if the file panel later moves or loses its connection.
    pub(super) tool_session: Option<Arc<RemoteSession>>,
    /// The tab it had last (a new pane opens on it).
    pub monitor_tab: monitor_view::Tab,
    /// What the monitor's checks answered; `None`: it makes none.
    monitor_checks: Option<monitor_glue::MonitorChecks>,
    /// The size each tool window was left in.
    tool_sizes: crate::toolwin::Sizes,
    /// The Docker pane was left as one list, not under stacks (`s`).
    docker_flat: bool,
    /// The files have the keys, though a tool window stands beside them.
    tool_away: bool,
    /// The computer and the folder the tool window was opened for.
    tool_at: (Option<String>, PathBuf),
    /// The key a tool window is handling is Esc.
    tool_esc: bool,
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
    /// The file that says a yes was given to sending names to OSV.dev
    /// (`None`: it is not kept).
    pub packages_consent: Option<PathBuf>,
    /// Held once by each list reader (packages, Docker, services, a
    /// server's monitor) still alive, and once by an open services window or
    /// server's monitor, for the readers it starts later. The windows are
    /// dropped before the count is read.
    pub(crate) list_readers: Arc<()>,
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
    /// The `.env` manager window (`HDIR-439`).
    pub env: Option<EnvPane>,
    /// The add / edit modal form over the `.env` window.
    pub env_form: Option<EnvForm>,
    /// `.env` writes still running after the `.env` window was closed.
    env_orphans: Vec<crate::env_view::PendingWrite>,
    /// Runner for `.env` reads/writes; tests may inject a fake (`None`: local disk).
    pub env_local: Option<Arc<dyn crate::env_run::EnvRunner>>,
    /// The companion tools window (`HDIR-456`).
    pub companion: Option<crate::companion_view::CompanionPane>,
    companion_serial: u64,
    /// The window of the plugins (`app/plugin_glue.rs`).
    pub(crate) plugin: Option<crate::plugin_view::PluginPane>,
    /// The read-only shared wiki tool window (`HDIR-497`).
    pub(crate) wiki_win: Option<crate::wiki_view::WikiPane>,
    /// What runs a plugin's command; tests give one that starts nothing.
    pub(crate) plugin_runner: Option<Arc<dyn crate::plugin::run::Runner>>,
    plugin_serial: u64,
    plugin_acts: plugin_action_glue::State,
    plugin_repo: plugin_repo_glue::State,
    /// Runner for companion tool probing/installs; tests may inject a fake.
    pub companion_local: Option<Arc<dyn crate::packages_run::Runner>>,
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
    /// Where the scripts it starts lie.
    scripts: Arc<crate::assoc::Scripts>,
    /// Text detection for Enter on a file without a rule; tests inject fakes.
    pub text_probe: TextProbe,
    /// Reads plain text from the OS clipboard (injectable for tests).
    pub(crate) clipboard_read: fn(Duration) -> Result<String, String>,
    pending_run: Option<RunJob>,
    /// The new version check (HDIR-268); `None` until real start-up turns
    /// it on ([`App::enable_update_check`]), so tests never have one.
    update: Option<Box<update_glue::Updates>>,
    offline_offer: offline_offer_glue::OfflineOffer,
    /// The look at Downloads, the trash and the disk (HDIR-528); `None` until
    /// real start-up turns it on, as `update`.
    space: Option<Box<space_glue::SpaceNotice>>,
    /// Update commands waiting for the terminal.
    pending_update: Option<update_glue::UpdateJob>,
    /// The version whose update started this process, until it was said.
    updated_from: Option<crate::update::Version>,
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
    /// Active Tab-completion list for quick filter or `+`/`-` pattern dialog (`HDIR-472`).
    filter_complete: Option<filter_glue::FilterCompletion>,
    /// Held-Enter guard after confirming a filter completion candidate.
    filter_took_enter: Option<Instant>,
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
    /// The run ends to start again (see [`App::restart_wanted`]).
    restart: bool,
    /// The quit steps said something: it is to be read before a new screen.
    pub(crate) exit_said: bool,
    /// The single probe worker in flight, if any.
    probe: Option<ProbeLoad>,
    /// A newer request waiting for the running probe to finish.
    probe_next: Option<ProbeReq>,
    probe_gen: u64,
    /// Results of background spawns, shown by `tick`.
    pub(crate) spawn_tx: Sender<String>,
    /// What the clipboard can use here (SSH, tmux, OS command).
    clip_env: crate::clipboard::ClipEnv,
    /// Runs the OS clipboard command on a worker thread.
    clip_runner: Arc<dyn crate::clipboard::ClipRunner>,
    /// OSC 52 sequences waiting for the main loop to write between frames.
    osc_out: std::collections::VecDeque<Vec<u8>>,
    /// An OS clipboard command is running: one at a time, so a held key
    /// cannot pile up processes and the newest copy is never overtaken.
    clip_busy: Arc<AtomicBool>,
    /// The clipboard programs that did not answer.
    clip_slow: Arc<crate::clipboard::Slow>,
    /// From a worker: an OSC 52 sequence, and what to say of it.
    clip_osc_rx: Receiver<(Vec<u8>, String)>,
    clip_osc_tx: Sender<(Vec<u8>, String)>,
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
    /// A new version of hdir is fetched.
    new_copy: Option<new_copy_glue::NewCopyJob>,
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
    /// The server whose folders it shows; `None`: this computer's.
    tree_server: Option<Arc<RemoteSession>>,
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
    /// When a menu key opened an input that was filled in already: an Enter
    /// read together with that key does not take it.
    filled_input_at: Option<Instant>,
    /// A `y` this soon after the run was pasted, not typed.
    pub palette_paste_gap: Duration,
    /// The jump to a favorite or often-visited folder (Alt+Z), a popup.
    pub dir_jump: Option<crate::dirjump_view::DirJumpView>,
    /// hdir's own record of the folders visited (frecency), saved in
    /// `visits.toml`.
    pub(crate) visits: crate::frecency::Frecency,
    /// Per panel: the folder being watched and since when (unix seconds):
    /// it counts as a visit once the user stayed `VISIT_DWELL_SECS`.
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
    /// Two `.env` files compared by variable (HDIR-441), full screen.
    pub env_compare: Option<crate::env_compare_view::EnvCompareView>,
    /// The folder compare (Ctrl+Y), full screen.
    pub dircmp: Option<crate::dircmp_view::DirCmpView>,
    /// The cleanup view (HDIR-255), over the panels.
    pub cleanup: Option<crate::cleanup_view::CleanupView>,
    /// The Downloads folder to clean up. Asked on the scan's worker.
    pub downloads_dir: cleanup_glue::Folder,
    /// The folder the open cleanup view reads, to read it again.
    cleanup_folder: Option<cleanup_glue::Folder>,
    cleanup_delete: Option<cleanup_glue::CleanupDelete>,
    /// What was seen of the items on their way to the trash.
    trash_seen: HashMap<PathBuf, Seen>,
    /// The items that have no trash, to be asked about.
    purge_offer: Option<Offer>,
    /// The question nobody asked for takes no keys before this time.
    purge_ready: Option<u64>,
    /// The trash jobs whose refusals the red question is about: they do not
    /// make it ask a second time.
    purge_despite: Vec<JobId>,
    /// What a cleanup scan saw of the items of the red question.
    purge_rechecks: Vec<crate::cleanup::Candidate>,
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
    clip_read: Option<(field_paste_glue::PasteTo, Receiver<Result<String, String>>)>,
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
    /// Dedicated single-slot channel for passive Favorites/Recent hover-sync
    /// reads so a slow share never starves `TREE_READERS`.
    tree_sync_tx: Sender<TreeListing>,
    tree_sync_rx: Receiver<TreeListing>,
    tree_sync_queue: VecDeque<PathBuf>,
    tree_sync_running: bool,
    tree_sync_due: Option<(Instant, Instant)>,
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
    /// The same for servers: one that is silent takes no place of a walk or
    /// a search on this computer.
    server_walkers_live: Arc<std::sync::atomic::AtomicUsize>,
    pub tree_device: TreeDevice,
    /// The properties popup (Alt+I) and its reader.
    pub props: crate::props::Props,
    /// The index of names the system keeps.
    index_env: crate::name_index::Env,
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
    /// Looks on worker threads for the favorites a delete took away.
    fav_gone: Vec<mpsc::Receiver<Vec<PathBuf>>>,
    /// What the `sudo` delete on the terminal was asked to delete.
    sudo_deleting: Vec<PathBuf>,
    /// The device of each folder around a delete's targets, as it was when
    /// the question came.
    fav_devices: Arc<std::sync::Mutex<std::collections::HashMap<PathBuf, u64>>>,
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
    /// The goto on its way is one of the Docker window's (`o`).
    docker_goes: bool,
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

/// How hdir is to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leaving {
    /// The shell follows the active panel.
    Cd,
    NoCd,
    /// Start again where the panels are (HDIR-428).
    Restart,
}

impl Leaving {
    /// What the key of `action` asks for.
    fn of(action: Action) -> Option<Leaving> {
        match action {
            Action::Quit => Some(Leaving::Cd),
            Action::QuitNoCd => Some(Leaving::NoCd),
            Action::Restart => Some(Leaving::Restart),
            _ => None,
        }
    }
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
        let (tree_sync_tx, tree_sync_rx) = mpsc::channel();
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
            theme_chosen: None,
            fail_box: Default::default(),
            esc_spares_filter: false,
            key_down: None,
            key_held: KeyHeld::No,
            key_cleared: false,
            setting_win: None,
            setting_threads: Default::default(),
            setting_left: Vec::new(),
            faillog: None,
            recipes: None,
            recipe: Default::default(),
            faillog_threads: Default::default(),
            journal_win: None,
            journal_threads: Default::default(),
            journal_log: Default::default(),
            journal_job: None,
            journal_deleting: None,
            journal_trashed_before: Default::default(),
            journal_preview: None,
            journal_run: None,
            undone_id: None,
            launch_failures: Default::default(),
            failure_log: Default::default(),
            undo_refused: false,
            perm_failed: Default::default(),
            perm_noted: Default::default(),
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
            last_touch: None,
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
            incoming: Default::default(),
            page_height: 1,
            fetcher: if cfg!(test) {
                None
            } else {
                Some(crate::fetcher::Fetcher::new(crate::gitstat::provider()))
            },
            quick_view: false,
            preview_full: false,
            panel_count: Default::default(),
            third_override: None,
            term_width: 80,
            term_height: 24,
            perm_records: None,
            mono_epoch: Instant::now(),
            burst: false,
            pasted: pasted_glue::Pasted::default(),
            perm_record_hook: None,
            perm_delete_hook: None,
            theme: theme::builtin("mdir").expect("mdir is built in"),
            remote_theme_cache: theme::RemoteThemeCache::build(
                &theme::RemoteThemePolicy::default(),
                &theme::builtin("mdir").expect("mdir is built in"),
                &[],
                true,
            ),
            mode: Mode::Classic,
            config_dir: None,
            wiki: Default::default(),
            start: Default::default(),
            settings: config::load_settings(None),
            icons_on: false,
            host: None,
            top_load: Default::default(),
            server_loads: Vec::new(),
            load_only: false,
            owners: Default::default(),
            // Tests never look at the real terminal: only a forced `nerd` is on.
            icons_resolve: if cfg!(test) {
                |m| m == crate::icons::IconMode::Nerd
            } else {
                crate::nerdfont::system_resolve
            },
            icons_auto: None,
            truecolor: true,
            env_truecolor: true,
            screen: None,
            editor_vars: (std::env::var("VISUAL").ok(), std::env::var("EDITOR").ok()),
            editor_runner: editor::system_runner(),
            pending_edit: None,
            config_reread: false,
            config_note: None,
            config_telling: None,
            undone_rename: None,
            undo_older: None,
            waiting_edit: None,
            waiting_wiki_edit: None,
            waiting_run: None,
            waiting_ask: None,
            sudo_gate: sudo_delete_glue::SudoGate::system(),
            sudo_delete_ask: None,
            waiting_instead: None,
            undone_gone: Default::default(),
            uploads: Vec::new(),
            uploader: Arc::new(remote_ops::upload_replace),
            failed_copies: Vec::new(),
            keep_temp: Vec::new(),
            open_copy: false,
            preview: PreviewState::new(),
            preview_runner: Arc::new(preview::preview_path),
            pixels: None,
            in_window: false,
            reads_server_home: false,
            server_home_seen: [false; 2],
            picture_budget: crate::picture::SEQUENCE_MAX,
            cell: (1, 2),
            picture_shown: None,
            away: Arc::new(crate::cloud::path_not_downloaded),
            preview_debounce: Duration::from_millis(80),
            viewer: None,
            viewer_loader: Arc::new(|p| preview::preview_path_with(p, preview::Limits::VIEWER)),
            viewer_load: None,
            viewer_session: None,
            viewer_readonly: None,
            viewer_back: None,
            follow: None,
            du: None,
            monitor: None,
            tool_session: None,
            monitor_tab: monitor_view::Tab::default(),
            monitor_checks: None,
            tool_sizes: Default::default(),
            docker_flat: false,
            tool_away: false,
            tool_at: Default::default(),
            tool_esc: false,
            tool_lead: None,
            window_jump: None,
            docker: None,
            docker_local: docker_glue::default_local(),
            services: None,
            services_local: services_glue::default_local(),
            packages: None,
            packages_local: packages_glue::default_local(),
            packages_consent: packages_glue::default_consent(),
            list_readers: Arc::default(),
            reader_stop: toolwin_glue::READER_STOP,
            cron: None,
            cron_form: None,
            cron_orphans: Vec::new(),
            cron_local: cron_glue::default_local(),
            env: None,
            env_form: None,
            env_orphans: Vec::new(),
            env_local: None,
            companion: None,
            companion_serial: 0,
            plugin: None,
            plugin_runner: None,
            wiki_win: None,
            plugin_serial: 0,
            plugin_acts: Default::default(),
            plugin_repo: Default::default(),
            companion_local: None,
            cron_backups: cron_glue::default_backups(),
            git: None,
            git_reader: git_glue::default_reader(),
            git_writer: git_write_glue::default_writer(),
            git_write: git_write_glue::Writing::default(),
            pending_large: None,
            archive_ask_bytes: crate::archive::ASK_BYTES,
            menu: None,
            launcher: launcher::system_launcher(),
            scripts: Arc::new(crate::assoc::Scripts::new(std::env::temp_dir())),
            text_probe: Arc::new(probe_text),
            clipboard_read: crate::clipboard::read_text,
            pending_run: None,
            update: None,
            offline_offer: Default::default(),
            space: None,
            pending_update: None,
            updated_from: None,
            pending_packages: None,
            packages_pasted: None,
            packages_last_key: None,
            keys_seen: 0,
            cmdline: None,
            filter_input: None,
            filter_complete: None,
            filter_took_enter: None,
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
            restart: false,
            exit_said: false,
            probe: None,
            probe_next: None,
            probe_gen: 0,
            clip_env: if cfg!(test) {
                crate::clipboard::ClipEnv::default()
            } else {
                crate::clipboard::ClipEnv::detect()
            },
            clip_runner: Arc::new(crate::clipboard::RealRunner {
                timeout: crate::clipboard::OS_TIMEOUT,
            }),
            osc_out: std::collections::VecDeque::new(),
            clip_busy: Arc::new(AtomicBool::new(false)),
            clip_slow: Arc::default(),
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
            new_copy: None,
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
            tree_server: None,
            search: None,
            search_flags: crate::search::Flags::default(),
            jump: None,
            palette: None,
            palette_recent: Vec::new(),
            palette_settle: PALETTE_SETTLE,
            palette_guard_until: None,
            palette_at: None,
            palette_ran_at: None,
            filled_input_at: None,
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
            env_compare: None,
            dircmp: None,
            cleanup: None,
            downloads_dir: cleanup_glue::default_downloads(),
            cleanup_folder: None,
            cleanup_delete: None,
            trash_seen: HashMap::new(),
            purge_offer: None,
            purge_ready: None,
            purge_despite: Vec::new(),
            purge_rechecks: Vec::new(),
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
            tree_sync_tx,
            tree_sync_rx,
            tree_sync_queue: VecDeque::new(),
            tree_sync_running: false,
            tree_sync_due: None,
            tree_reader: Arc::new(crate::tree::read_subdirs),
            tree_queue: VecDeque::new(),
            tree_running: 0,
            tree_walk: None,
            tree_walk_id: 0,
            walkers_live: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            server_walkers_live: Arc::default(),
            tree_device: Arc::new(crate::search::device_of),
            props: crate::props::Props::new(),
            index_env: crate::name_index::Env::system(),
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
            fav_gone: Vec::new(),
            sudo_deleting: Vec::new(),
            fav_devices: Default::default(),
            fav_check_wanted: false,
            fav_absent: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            place_tx,
            place_rx,
            place_asked: Vec::new(),
            place_wanted: None,
            docker_goes: false,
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
    let done = match kind {
        JobKind::Copy => crate::tr!("복사 완료: {n}개", "Copied {n} items"),
        JobKind::Move => crate::tr!("이동 완료: {n}개", "Moved {n} items"),
        JobKind::Delete => String::new(),
    };
    summary_with(done, kind, report)
}

/// The same for an extraction into the folder `to`.
fn extract_summary(to: &str, report: &OpReport) -> String {
    let (n, to) = (report.copied, ui::tail_width(to, 40));
    let done = crate::tr!("압축 풀기 완료: {n}개 → {to}", "Unpacked {n} items → {to}");
    summary_with(done, JobKind::Copy, report)
}

/// `done` is said when it is done; what else came of it follows.
fn summary_with(done: String, kind: JobKind, report: &OpReport) -> String {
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
            let mut s = done;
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
        // a folder stopped part way is partly gone for good too
        if ok > 0 || report.partial > 0 {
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
/// What [`crate::permdel::record_of`] said of one target.
type Recorded = Result<crate::permdel::Record, Option<String>>;

/// An item as the user saw it when it was sent to the trash.
struct Seen {
    listed: Listed,
    /// Where a cleanup scan offered it.
    offered: Option<crate::cleanup::Candidate>,
}

/// "There is no trash there: delete for good?", not yet asked.
#[derive(Default)]
struct Offer {
    items: Vec<(PathBuf, Seen)>,
    jobs: Vec<JobId>,
    /// What stopped the first of them that says so.
    cause: Option<String>,
}

struct PermRecords {
    rx: Receiver<Vec<(Recorded, Option<Listed>)>>,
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

/// The first line of the permanent-delete questions of the remote panel and
/// the trash view: the total, then that it cannot be undone.
fn permanent_head(n: usize) -> String {
    crate::tr!(
        "{n}개를 영구 삭제합니다 · 되돌릴 수 없습니다",
        "{n} item(s) will be permanently deleted · cannot be undone"
    )
}

/// How long an upload is waited for once hdir was ended by force (HDIR-337).
const FORCED_UPLOAD_WAIT: Duration = Duration::from_secs(10);
use crate::fail_box::Failure;
use fail_glue::pack_failed_title;
use hangul_glue::HangulNotice;

mod action_glue;
mod alias_glue;
mod box_glue;
mod checksum_glue;
mod cleanup_glue;
mod cmdline_glue;
mod companion_glue;
mod compare_glue;
mod complete_glue;
mod context_menu_glue;
mod copy_path_glue;
mod cron_glue;
mod delete_glue;
mod dialog_glue;
mod docker_glue;
mod docker_places_glue;
mod draw_glue;
mod drop_glue;
mod du_glue;
mod edit_glue;
mod env_compare_glue;
mod env_glue;
mod fail_glue;
mod faillog_glue;
mod fav_glue;
mod fetch_glue;
mod field_paste_glue;
mod filter_glue;
mod find_glue;
mod finder_glue;
mod follow_glue;
mod gather_glue;
mod git_clone_glue;
mod git_glue;
mod git_write_glue;
mod go_on_glue;
mod goto_glue;
mod hangul_glue;
mod hint_glue;
mod hotlist_glue;
mod input_glue;
mod job_end_glue;
mod job_list_glue;
mod jobwin_glue;
mod journal_glue;
mod journal_undo_glue;
mod jump_glue;
mod leader_glue;
mod load_glue;
mod location_glue;
mod menu_glue;
mod monitor_glue;
mod mouse_glue;
mod new_copy_glue;
mod new_name_glue;
mod news_glue;
mod offline_offer_glue;
mod open_glue;
mod open_in_glue;
mod pack_glue;
mod packages_glue;
mod pair_glue;
mod palette_glue;
mod panes_glue;
mod pasted_glue;
mod perm_glue;
mod place_glue;
mod plugin_action_glue;
mod plugin_form_glue;
mod plugin_glue;
mod plugin_repo_glue;
mod preview_full_glue;
mod preview_glue;
mod queue_glue;
mod quit_glue;
mod quit_jobs_glue;
mod recipe_glue;
mod rename_glue;
mod server_glue;
mod server_home_glue;
mod services_glue;
mod setting_glue;
mod settings_glue;
mod shell_glue;
mod space_glue;
mod ssh_glue;
mod start_glue;
mod subshell_glue;
mod sudo_delete_glue;
mod sudoedit_glue;
mod sysmon_glue;
mod theme_paste_glue;
mod tick_glue;
mod toolwin_glue;
mod trash_view_glue;
mod tree_glue;
mod undo_glue;
mod update_glue;
mod upload_glue;
mod viewer_glue;
mod visits_glue;
mod why_not_glue;
mod wiki_glue;
mod wiki_write_glue;
mod windows_glue;
mod work;

#[cfg(test)]
use dialog_glue::server_link_end;
#[cfg(test)]
use job_end_glue::conflict_dialog;
#[cfg(test)]
use load_glue::not_in_list_note;
#[cfg(test)]
use menu_glue::{
    MENU_ALIASES, MENU_COLUMNS, MENU_COMPARE, MENU_DIRCMP, MENU_DIRJUMP, MENU_FAILURES,
    MENU_FAVORITES, MENU_FIND, MENU_FOLLOW, MENU_HISTORY, MENU_JOBS, MENU_JUMP, MENU_PALETTE,
    MENU_PLACES, MENU_PURGE, MENU_QUICK, MENU_REFRESH, MENU_RENAME, MENU_SETTINGS, MENU_SORT,
    MENU_SUBSHELL, MENU_THEME, MENU_TREE,
};
#[cfg(test)]
use panes_glue::third_refused;
#[cfg(test)]
use place_glue::{PLACE_CHECKS, PLACE_CHECKS_MAX};
#[cfg(all(test, unix))]
use preview_glue::{hook_for, read_local};
#[cfg(test)]
use queue_glue::{list_id, restore_selection};
#[cfg(test)]
use tree_glue::{TREE_READERS, TREE_WALK_FOLDERS};

#[cfg(test)]
mod tests;
