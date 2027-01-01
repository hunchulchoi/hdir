//! Undo of a whole record of the journal (HDIR-569), on this computer, and
//! of some records of a server ([`server`], HDIR-585).
//!
//! The rules are those of Ctrl+Z ([`crate::undo`]): nothing is overwritten,
//! and what cannot be told for sure is left alone and said. A record may be
//! days old, so [`plan`] looks at every item, and [`run`] looks again right
//! before it acts. What is moved, renamed and restored goes through
//! [`UndoStack::apply_with_store`]; a new folder or file goes to the trash,
//! and so does a copy. A change of permissions or of the owner puts the old
//! value back, only while the item still has the new one.
//!
//! **A copy** is only ever sent to the trash, never deleted for good. A
//! copied folder is counted again, as its own time says nothing of what was
//! added deep inside. **Known limit:** a file in it that was changed and
//! kept its size is not seen; it is in the trash, not gone.
//!
//! **Known limit:** the undo line is written once, when a run ends. If hdir is
//! killed while one runs, no line is written: the record still says it can be
//! undone, and only the checks of each item keep it from being done again.
//!
//! **Known limit:** the checks and the step that acts are apart, by path, as
//! with Ctrl+Z: what another program puts there in between is not seen.
//!
//! **Known limit (macOS):** copies go to the Finder up to
//! [`TrashBackend::batch`] at a time, looked at once before. While its box (a
//! password) waits, the rest of them wait with it, and what changes then is
//! not seen; they go to the trash, not for good. A Finder that was cut off may
//! still move some: those are recorded as not undone.
//!
//! A folder that was removed is made again with the default permissions, not
//! those it had.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use ::trash::TrashItem;

use crate::i18n::t;
use crate::journal::{Back, Entry, Item, Op, PARTIAL, Place, Stored, UndoItem};
use crate::mark::Marks;
use crate::perms::PutBack;
use crate::rename::Group;
use crate::trash::{TrashBackend, TrashedItem, Watch};
use crate::undo::{UndoApplied, UndoOp, UndoStack};

pub mod server;

/// What is at a path (no link followed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// Device and inode, or volume serial and file index.
    pub id: Option<(u64, u64)>,
    pub dir: bool,
    /// A regular file.
    pub file: bool,
    pub len: u64,
    pub mtime: Option<i64>,
    /// Permission bits (Unix).
    pub mode: u32,
    /// User and group (Unix).
    pub owner: (u32, u32),
    /// A folder with nothing in it, or a file with no byte.
    pub empty: bool,
    /// A symlink or a junction.
    pub link: bool,
    /// Status change time (Unix).
    pub ctime: Option<i64>,
}

pub trait Disk {
    fn look(&self, path: &Path) -> io::Result<Option<Found>>;

    /// What a folder on the way is: `Some(true)` a link, `None` not there.
    fn folder(&self, path: &Path) -> io::Result<Option<bool>> {
        Ok(self.look(path)?.map(|f| f.link))
    }

    /// Files and bytes a folder holds, as a copy counts them. Blocking.
    /// `stop` ends it with [`io::ErrorKind::Interrupted`].
    fn count(&self, _path: &Path, _stop: &dyn Fn() -> bool) -> io::Result<(u64, u64)> {
        Err(io::ErrorKind::Unsupported.into())
    }

    /// Is what is at `path`, found as `found`, a folder with nothing in it or
    /// a file with no byte?
    fn empty(&self, _path: &Path, found: &Found) -> io::Result<bool> {
        Ok(found.empty)
    }

    /// What is at `path` with a link to a folder followed, where `path` is
    /// the old folder of a move on a server.
    fn target(&self, path: &Path) -> io::Result<Option<Found>> {
        self.look(path)
    }

    /// May whoever runs hdir give an item of the user `now` back to `was`?
    fn may_give(&self, _was: u32, _now: u32) -> bool {
        true
    }
}

/// What is known of the trash.
pub enum Bin<'a> {
    /// No list of it here (macOS).
    NoView,
    Listed(&'a [TrashItem]),
    Unreadable(String),
}

/// Why a record as a whole cannot be undone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cannot {
    Permanent,
    Server,
    Recipe,
    Plugin,
    /// Below folders the values before are not kept.
    Recursive,
    AlreadyUndone,
    Nothing,
}

/// Why an item is left as it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    AlreadyUndone,
    Partial,
    Merged,
    NoIdentity,
    Gone,
    OtherFile,
    Changed,
    Taken,
    NotEmpty,
    TrashGone,
    NoTrashEntry,
    UseFinder,
    ChangedSince,
    LinkParent,
    /// A copy replaced a file: trashing the copy would not bring it back.
    Overwritten,
    /// A download recorded without [`Entry::knows_replaced`].
    ReplaceUnknown,
    /// The source of a copy went after the preview, which did not say so.
    SourceGone,
    /// The set-id bits of an item that changed since.
    SetId,
    /// The same on a server, where that cannot be told at all.
    SetIdThere,
    /// On a server, a link has the name: it is never changed.
    IsLink,
    /// A folder on a server, which has no trash.
    ServerFolder,
    /// The file here that was uploaded is not as it was sent.
    NoOriginal,
    /// The folder a move on a server came from is not there, or its path
    /// leads to another one.
    OldFolder,
    /// That folder is on another file system now.
    OtherDevice,
    /// A copied folder that holds another number of files or bytes, or was
    /// never counted.
    MaybeChanged,
    SameAsSource,
    NoTrash,
    Recursive,
    NeedsRoot,
    Unreadable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The item of the record.
    pub index: usize,
    pub name: String,
    /// Where it is now (empty for the trash).
    pub now: PathBuf,
    /// Where it was before the operation.
    pub was: PathBuf,
    pub skip: Option<Why>,
    /// A later record moved or removed it.
    pub later: bool,
    /// Size of a file.
    pub size: Option<u64>,
    /// Folders that have to be made again, the outermost first.
    pub make: Vec<PathBuf>,
    /// A copy whose source is not at its place any more: it may be the last.
    pub source_gone: bool,
    /// Of permissions or an owner: what it is now and would be again.
    pub value: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// The folders counted, to spare the run a second walk.
    pub counted: Counts,
    pub rows: Vec<Row>,
    /// Items the record only counted.
    pub unnamed: usize,
}

impl Plan {
    pub fn go(&self) -> impl Iterator<Item = &Row> {
        self.rows.iter().filter(|r| r.skip.is_none())
    }

    /// What the one who answers the preview has been told.
    pub fn told(&self) -> Told {
        Told {
            counts: self.counted.clone(),
            gone: (self.go().filter(|r| r.source_gone))
                .map(|r| r.index)
                .collect(),
        }
    }
}

/// What a preview found and said, for the run that follows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Told {
    /// The folders it counted.
    pub counts: Counts,
    /// The items whose source is gone.
    pub gone: HashSet<usize>,
}

/// The word a record has in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    CanUndo,
    Partly,
    Undone,
    PartlyUndone,
    Cannot,
    /// What the system's trash alone can put back.
    Finder,
}

impl Cannot {
    pub fn text(self) -> &'static str {
        match self {
            Cannot::Permanent => t(
                "영구 삭제는 되돌릴 수 없음",
                "A permanent delete cannot be undone",
            ),
            Cannot::Recursive => t(
                "되돌릴 수 없음: 하위 항목의 이전 값을 모름",
                "cannot undo: the previous values below are not known",
            ),
            Cannot::Recipe => t(
                "배포 레시피 실행은 되돌릴 수 없음",
                "The run of a deploy recipe cannot be undone",
            ),
            Cannot::Plugin => t(
                "플러그인이 한 일은 hdir가 되돌릴 수 없음",
                "What a plugin did cannot be undone by hdir",
            ),
            Cannot::Server => t(
                "서버에서 한 이 작업은 되돌릴 수 없음",
                "This cannot be undone on a server",
            ),
            Cannot::AlreadyUndone => t("이미 되돌린 작업", "Already undone"),
            Cannot::Nothing => t("되돌릴 것이 없음", "Nothing to undo"),
        }
    }
}

impl Why {
    pub fn text(&self) -> String {
        match self {
            Why::AlreadyUndone => t("이미 되돌림", "already undone"),
            Why::Partial => t(
                "일부만 처리된 항목이라 어디까지인지 알 수 없음",
                "only partly done, how far cannot be told",
            ),
            Why::Merged => t(
                "안전하게 되돌릴 수 없음: 있던 폴더에 합쳐짐",
                "cannot undo safely: it was merged into a folder that was there",
            ),
            Why::NoIdentity => t(
                "식별값이 없어 같은 것인지 알 수 없음",
                "no identity was recorded, it cannot be told apart",
            ),
            Why::Gone => t("그 자리에 없음", "it is not there"),
            Why::OtherFile => t("다른 파일이 그 이름을 씀", "another file has that name"),
            Why::Changed => t("그 뒤에 바뀜", "changed after the operation"),
            Why::Taken => t(
                "원래 자리에 다른 것이 있음",
                "something else is at its old place",
            ),
            Why::NotEmpty => t("비어 있지 않음", "not empty"),
            Why::TrashGone => t(
                "휴지통에 없음 (비웠거나 이미 복원)",
                "not in the trash (emptied or restored)",
            ),
            Why::NoTrashEntry => t("휴지통 항목이 기록되지 않음", "no trash entry was recorded"),
            Why::UseFinder => t(
                "Finder에서 '되돌려 놓기'로 복원하세요",
                "restore it in Finder with 'Put Back'",
            ),
            Why::ChangedSince => t("바뀜", "changed since"),
            Why::LinkParent => t("원래 폴더가 링크로 바뀜", "its folder is now a link"),
            Why::Overwritten => t("덮어쓴 파일은 되돌릴 수 없음", "it replaced a file"),
            Why::ReplaceUnknown => t(
                "덮어썼는지 알 수 없는 예전 기록",
                "an older record: it may have replaced a file",
            ),
            Why::SourceGone => t("원본이 이제 없음", "the original is gone"),
            Why::SetId => t(
                "그 뒤에 바뀌어 setuid·setgid는 되돌리지 않음",
                "changed since: setuid/setgid bits are not given back",
            ),
            Why::SetIdThere => t(
                "서버에서는 setuid·setgid를 되돌리지 않음",
                "setuid/setgid bits are not given back on a server",
            ),
            Why::IsLink => t("링크는 바꾸지 않음", "a link is never changed"),
            Why::ServerFolder => t(
                "서버에는 휴지통이 없어 폴더는 지우지 않음",
                "a server has no trash: folders are not removed",
            ),
            Why::NoOriginal => t(
                "이 컴퓨터의 원본이 없거나 바뀌어, 서버의 복사본을 지우지 않음",
                "the original here is gone or changed: the copy on the server stays",
            ),
            Why::OldFolder => t(
                "원래 폴더가 없거나 다른 폴더임",
                "its old folder is gone or is another one",
            ),
            Why::OtherDevice => t(
                "원래 폴더가 다른 파일시스템에 있음",
                "its old folder is on another file system",
            ),
            Why::MaybeChanged => t(
                "그 뒤에 바뀌었을 수 있음",
                "may have changed after the operation",
            ),
            Why::SameAsSource => t("원본 자체임", "it is the source itself"),
            Why::NoTrash => t("휴지통이 없는 곳", "no trash there"),
            Why::Recursive => t(
                "되돌릴 수 없음: 하위 항목의 이전 값을 모름",
                "cannot undo: the previous values below are not known",
            ),
            Why::NeedsRoot => t(
                "관리자 권한(sudo)이 있어야 소유자를 되돌림",
                "only an administrator (sudo) can give it back",
            ),
            Why::Unreadable(e) => return crate::compare_view::sanitize(e),
        }
        .to_string()
    }
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::CanUndo => t("되돌리기 가능", "can undo"),
            State::Partly => t("일부만 가능", "partly"),
            State::Undone => t("되돌림 완료", "undone"),
            State::PartlyUndone => t("일부 되돌림", "partly undone"),
            State::Cannot => t("되돌릴 수 없음", "cannot undo"),
            State::Finder => t("Finder에서 되돌리기", "put back in Finder"),
        }
    }
}

#[cfg(unix)]
fn mode_of(meta: &std::fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(meta) & 0o7777
}

#[cfg(unix)]
fn ctime_of(meta: &std::fs::Metadata) -> Option<i64> {
    use std::os::unix::fs::MetadataExt;
    let secs = meta.ctime().checked_mul(1_000_000_000)?;
    secs.checked_add(meta.ctime_nsec())
}

#[cfg(not(unix))]
fn ctime_of(_: &std::fs::Metadata) -> Option<i64> {
    None
}

#[cfg(unix)]
fn owner_of(meta: &std::fs::Metadata) -> (u32, u32) {
    use std::os::unix::fs::MetadataExt;
    (meta.uid(), meta.gid())
}

#[cfg(not(unix))]
fn mode_of(_: &std::fs::Metadata) -> u32 {
    0
}

#[cfg(not(unix))]
fn owner_of(_: &std::fs::Metadata) -> (u32, u32) {
    (0, 0)
}

/// The filesystem.
pub struct RealDisk;

impl Disk for RealDisk {
    /// (nothing is listed: a folder on the way may not allow it)
    fn folder(&self, path: &Path) -> io::Result<Option<bool>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) => Ok(Some(meta.file_type().is_symlink())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn may_give(&self, was: u32, now: u32) -> bool {
        #[cfg(unix)]
        // SAFETY: no arguments, cannot fail
        return was == now || unsafe { libc::geteuid() } == 0;
        #[cfg(not(unix))]
        {
            let _ = (was, now);
            true
        }
    }

    fn count(&self, path: &Path, stop: &dyn Fn() -> bool) -> io::Result<(u64, u64)> {
        let all = [path.to_path_buf()];
        let held = crate::fs_ops::measure_cancellable(&all, stop)?;
        held.map(|t| (t.files, t.bytes))
            .ok_or_else(|| io::ErrorKind::Interrupted.into())
    }

    fn empty(&self, path: &Path, found: &Found) -> io::Result<bool> {
        // (a junction, too: nothing behind a link is listed)
        if found.dir && !found.link {
            return Ok(std::fs::read_dir(path)?.next().is_none());
        }
        Ok(found.empty)
    }

    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        // (a junction, too, and nothing behind a link is listed)
        let link = meta.file_type().is_symlink();
        // (a folder is not listed here: it may not allow it)
        let empty = meta.is_file() && meta.len() == 0;
        Ok(Some(Found {
            id: crate::permdel::file_id(path, false)
                .ok()
                .map(|id| (id.0, id.1)),
            dir: meta.is_dir(),
            file: meta.is_file(),
            len: meta.len(),
            mtime: meta.modified().ok().and_then(crate::journal::nanos),
            mode: mode_of(&meta),
            owner: owner_of(&meta),
            empty,
            link,
            ctime: ctime_of(&meta),
        }))
    }
}

/// What the trash holds, when `entry` needs to know. Blocking.
pub fn look_in_trash(
    entry: &Entry,
    store: &dyn TrashBackend,
) -> Result<Option<Vec<TrashItem>>, String> {
    if entry.op != Op::Trash || !store.supports_view() {
        return Ok(None);
    }
    store.list_items().map(Some)
}

/// [`plan`] with what [`look_in_trash`] found.
pub fn plan_now(
    entry: &Entry,
    later: &[Entry],
    disk: &dyn Disk,
    store: &dyn TrashBackend,
    only: Option<&HashSet<usize>>,
) -> Plan {
    let looked = look_in_trash(entry, store);
    let bin = match &looked {
        Ok(Some(list)) => Bin::Listed(list),
        Ok(None) => Bin::NoView,
        Err(e) => Bin::Unreadable(e.clone()),
    };
    plan(entry, later, disk, &bin, only)
}

/// What came of [`run`].
#[derive(Debug, Default)]
pub struct Ran {
    /// The items that are back, by where they were.
    pub done: Vec<PathBuf>,
    /// Those that were to go back and did not: name and why.
    pub skipped: Vec<(String, String)>,
    /// Trouble that was said by what did the work.
    pub errors: Vec<String>,
    /// What was taken away, as the panels spell it.
    pub gone: Vec<PathBuf>,
    /// As in [`crate::undo::UndoApplied`].
    pub moved: Vec<(PathBuf, PathBuf)>,
    pub back: Vec<(PathBuf, PathBuf)>,
    pub anew: Vec<PathBuf>,
    pub stranded: Vec<(String, String)>,
    /// Items left under another name: `(where it was, where it is)`.
    pub stuck: Vec<(PathBuf, PathBuf)>,
    /// Items not begun because the undo was cancelled.
    pub cancelled: usize,
    /// The rename that gives a name left half way its old one.
    pub retry: Option<UndoOp>,
    /// The server that it ran on (`None`: here).
    pub host: Option<String>,
    /// Items of which it is not known whether they are back.
    pub unknown: usize,
}

impl Ran {
    fn take(&mut self, done: UndoApplied) -> Result<(), String> {
        self.moved.extend(done.moved);
        self.back.extend(done.back);
        self.anew.extend(done.anew);
        self.stranded.extend(done.stranded);
        if matches!(done.retry, Some(UndoOp::Rename { .. })) {
            self.retry = done.retry;
        }
        done.message.map(drop)
    }

    fn skip(&mut self, row: &Row, why: String) {
        self.skipped.push((row.name.clone(), why));
    }

    /// The items for the undo line.
    pub fn items(&self) -> Vec<UndoItem> {
        let item = |path: &Path, result: &str, at: Option<&PathBuf>| UndoItem {
            path: Stored::of(path),
            result: result.to_string(),
            reason: None,
            at: at.map(Stored::of),
        };
        let done = self.done.iter().map(|p| item(p, crate::journal::OK, None));
        let stuck =
            (self.stuck.iter()).map(|(was, at)| item(was, crate::journal::FAILED, Some(at)));
        done.chain(stuck).collect()
    }
}

/// A row that the preview showed to go and that does not now.
fn changed(why: &Why) -> String {
    let since = Why::ChangedSince.text();
    match why {
        Why::ChangedSince => since,
        why => format!("{since}: {}", why.text()),
    }
}

fn noted(paths: &[&Row]) -> Marks {
    let mut marks = Marks::default();
    for row in paths {
        marks.note(&row.now);
    }
    marks
}

/// The rows that `moved` (of [`UndoApplied`]) left under another name:
/// `(where it was, where it is)`.
fn stuck_of(rows: &[&Row], moved: &[(PathBuf, PathBuf)]) -> Vec<(PathBuf, PathBuf)> {
    let left = |row: &&Row| {
        let (_, at) = moved.iter().find(|(from, _)| *from == row.now)?;
        (*at != row.was).then(|| (row.was.clone(), at.clone()))
    };
    rows.iter().filter_map(left).collect()
}

/// Undo the items `go` of `entry`, the ones the preview showed, which said
/// what is in `told`. Each is looked at again right before. A cancel of
/// `watch` stops it between two items. Blocking.
pub fn run(
    entry: &Entry,
    go: &HashSet<usize>,
    store: &dyn TrashBackend,
    watch: &Watch,
    told: Told,
) -> Ran {
    run_counted(entry, go, store, watch, told, &RealDisk)
}

/// What folders held at a count, and what they looked like then.
pub type Counts = HashMap<PathBuf, (Stamp, (u64, u64))>;

/// Which item, and when it was modified.
pub type Stamp = (Option<(u64, u64)>, Option<i64>);

/// [`run`] on a disk that a test gives. A folder that is still the same as
/// the preview counted it, modified at the same time, is not walked again.
pub fn run_counted(
    entry: &Entry,
    go: &HashSet<usize>,
    store: &dyn TrashBackend,
    watch: &Watch,
    told: Told,
    disk: &dyn Disk,
) -> Ran {
    let stop = || watch.cancelled();
    let undo = Undo {
        entry,
        store,
        watch,
        disk: &Kept::new(disk, told.counts, &stop),
        gone: told.gone,
    };
    undo.run(go)
}

/// An undo that runs.
struct Undo<'a> {
    entry: &'a Entry,
    store: &'a dyn TrashBackend,
    watch: &'a Watch,
    disk: &'a dyn Disk,
    /// See [`Told::gone`].
    gone: HashSet<usize>,
}

impl Undo<'_> {
    /// Look at the items `of` now: those that may go, as rows. The others are
    /// noted in `ran`.
    fn look(&self, of: &HashSet<usize>, ran: &mut Ran) -> Vec<Row> {
        let plan = plan_now(self.entry, &[], self.disk, self.store, Some(of));
        let mut rows = Vec::new();
        for row in plan.rows.into_iter().filter(|r| of.contains(&r.index)) {
            let why = match &row.skip {
                None if row.source_gone && !self.gone.contains(&row.index) => Why::SourceGone,
                None => {
                    rows.push(row);
                    continue;
                }
                // (a count that was stopped says nothing of the item)
                Some(_) if self.watch.cancelled() => {
                    ran.cancelled += 1;
                    continue;
                }
                Some(why) => why.clone(),
            };
            ran.skip(&row, changed(&why));
        }
        rows
    }

    /// [`Self::look`] right before `rows` go.
    fn still(&self, rows: &[&Row], ran: &mut Ran) -> Vec<Row> {
        if self.watch.cancelled() {
            ran.cancelled += rows.len();
            return Vec::new();
        }
        let rows = self.look(&rows.iter().map(|r| r.index).collect(), ran);
        if self.watch.cancelled() {
            ran.cancelled += rows.len();
            return Vec::new();
        }
        rows
    }

    fn run(&self, go: &HashSet<usize>) -> Ran {
        let (entry, store) = (self.entry, self.store);
        let mut ran = Ran::default();
        let found = self.look(go, &mut ran);
        let mut rows: Vec<&Row> = found.iter().collect();
        let stopped = || self.watch.cancelled();
        match entry.op {
            Op::Copy | Op::Restore | Op::Mkdir | Op::NewFile => self.to_trash(&rows, &mut ran),
            Op::Move | Op::Chmod | Op::Chown => {
                // (what was changed last first: a folder that is closed again
                // would keep from what is in it)
                if entry.op != Op::Move {
                    rows.reverse();
                }
                for row in rows {
                    let spelled = crate::platform::spelled_out(&row.now);
                    for row in self.still(&[row], &mut ran) {
                        self.one(&row, spelled.clone(), &mut ran);
                    }
                }
            }
            Op::Rename | Op::BatchRename => {
                let spelled: Vec<PathBuf> = (rows.iter())
                    .map(|r| crate::platform::spelled_out(&r.now))
                    .collect();
                undo_names(entry, &rows, &spelled, store, &mut ran, stopped())
            }
            Op::Trash if stopped() => ran.cancelled += rows.len(),
            Op::Trash if rows.is_empty() => {}
            Op::Trash => {
                let items = rows
                    .iter()
                    .filter_map(|row| {
                        let item = &entry.items[row.index];
                        Some(TrashedItem {
                            id: item.trash_id.as_ref()?.os(),
                            path: row.was.clone(),
                            time_deleted: item.trashed_at?,
                        })
                    })
                    .collect();
                let said = ran.take(UndoStack::apply_with_store(UndoOp::Trash { items }, store));
                let why = said.err().unwrap_or_default();
                for row in &rows {
                    if ran.anew.contains(&row.was) {
                        ran.done.push(row.was.clone());
                    } else {
                        ran.skip(row, why.clone());
                    }
                }
            }
            Op::Delete | Op::Recipe | Op::Purge | Op::Plugin => {}
        }
        ran
    }

    /// Move `row` back, or give it its old permissions or owner.
    fn one(&self, row: &Row, spelled: PathBuf, ran: &mut Ran) {
        let entry = self.entry;
        if entry.op != Op::Move {
            // (it takes nothing away)
            match put_back(entry.op, &entry.items[row.index], &row.now) {
                Ok(()) => ran.done.push(row.was.clone()),
                Err(e) => ran.skip(row, e),
            }
            return;
        }
        let op = UndoOp::Move {
            pairs: vec![(row.was.clone(), row.now.clone())],
            removed_dirs: Vec::new(),
            marks: noted(&[row]),
        };
        let applied = UndoStack::apply_with_store(op, self.store);
        let back = applied.back.iter().any(|(from, _)| *from == row.now);
        match ran.take(applied) {
            Err(e) if !back => ran.skip(row, e),
            // (copied back, the old place not clean)
            said => {
                ran.errors.extend(said.err());
                ran.done.push(row.was.clone());
                ran.gone.push(spelled);
            }
        }
    }

    /// Send `rows` to the trash, never past it: where there is none, they
    /// stay. As many at a time as [`TrashBackend::batch`] says, each looked at
    /// right before its batch.
    fn to_trash(&self, rows: &[&Row], ran: &mut Ran) {
        // one for all: sent one after the other, they must not push each
        // other out of a bin that takes only so much
        let mut load = crate::recycle::Load::default();
        for batch in rows.chunks(self.store.batch().max(1)) {
            let rows = self.still(batch, ran);
            if rows.is_empty() {
                continue;
            }
            let spelled: Vec<PathBuf> = (rows.iter())
                .map(|r| crate::platform::spelled_out(&r.now))
                .collect();
            let paths: Vec<PathBuf> = rows.iter().map(|r| r.now.clone()).collect();
            let results = self.store.delete_watched(&paths, &mut load, self.watch);
            let mut ends: HashMap<PathBuf, Result<(), String>> = results.into_iter().collect();
            for (row, spelled) in rows.iter().zip(spelled) {
                match ends.remove(&row.now) {
                    Some(Ok(())) => {
                        ran.done.push(row.was.clone());
                        ran.gone.push(spelled);
                    }
                    Some(Err(e)) if crate::recycle::is_no_trash(&e) => {
                        ran.skip(row, Why::NoTrash.text());
                    }
                    Some(Err(e))
                        if self.watch.cancelled() && e == crate::trash::finder_cancelled_msg() =>
                    {
                        ran.cancelled += 1;
                    }
                    Some(Err(e)) => ran.skip(row, e),
                    None => ran.skip(
                        row,
                        t("휴지통 이동 결과 없음", "No result from moving to trash").into(),
                    ),
                }
            }
        }
    }
}

fn put_back(op: Op, item: &Item, path: &Path) -> Result<(), String> {
    let id = item.dev.zip(item.ino);
    let back = match op {
        Op::Chown => item
            .owner_now
            .zip(item.owner_was)
            .map(|(now, was)| PutBack::Owner { now, was }),
        _ => item
            .mode_now
            .zip(item.mode_was)
            .map(|(now, was)| PutBack::Mode {
                now,
                was,
                times: item.mtime.zip(item.ctime),
            }),
    };
    let (Some(id), Some(back)) = (id, back) else {
        return Err(Why::NoIdentity.text());
    };
    crate::perms::put_back(path, id, back)
}

/// Names go back in one step, so that swaps and chains come out right.
fn undo_names(
    entry: &Entry,
    rows: &[&Row],
    spelled: &[PathBuf],
    store: &dyn TrashBackend,
    ran: &mut Ran,
    stopped: bool,
) {
    if rows.is_empty() {
        return;
    }
    if stopped {
        ran.cancelled += rows.len();
        return;
    }
    let marks = noted(rows);
    let (said, back): (_, Vec<bool>) = if entry.op == Op::Rename {
        let row = rows[0];
        let op = UndoOp::Rename {
            from: row.was.clone(),
            to: row.now.clone(),
            marks,
        };
        let said = ran.take(UndoStack::apply_with_store(op, store));
        let ok = said.is_ok();
        (said, vec![ok])
    } else {
        let mut groups: Vec<Group> = Vec::new();
        let name = |p: &Path| p.file_name().and_then(|n| n.to_str()).map(str::to_string);
        for row in rows {
            let (Some(dir), Some(old), Some(new)) =
                (row.now.parent(), name(&row.was), name(&row.now))
            else {
                continue;
            };
            match groups.iter_mut().find(|g| g.dir == dir) {
                Some(g) => g.pairs.push((old, new)),
                None => groups.push(Group {
                    dir: dir.to_path_buf(),
                    pairs: vec![(old, new)],
                }),
            }
        }
        let root = entry.src.as_ref().map(|p| PathBuf::from(p.dir.os()));
        let op = UndoOp::BatchRenameIn {
            root: root.unwrap_or_default(),
            groups,
            marks,
        };
        let done = UndoStack::apply_with_store(op, store);
        let back = rows
            .iter()
            .map(|r| {
                done.moved
                    .iter()
                    .any(|(from, to)| *from == r.now && *to == r.was)
            })
            .collect();
        (ran.take(done), back)
    };
    ran.stuck = stuck_of(rows, &ran.moved);
    let why = said.err().unwrap_or_default();
    for ((row, ok), spelled) in rows.iter().zip(back).zip(spelled) {
        if ok {
            ran.done.push(row.was.clone());
            ran.gone.push(spelled.clone());
        } else {
            ran.skip(row, why.clone());
        }
    }
}

/// The server of a record that can be undone there: a rename, a move, a new
/// folder or file, or a change of permissions or of the owner, all on one
/// server; or an upload to one.
pub fn server_host(entry: &Entry) -> Option<&str> {
    let place = match (entry.op, &entry.src, &entry.dst) {
        (Op::Move, Some(src), Some(dst)) if src.host == dst.host => src,
        (Op::Copy, Some(src), Some(dst)) if src.kind == "local" => dst,
        (Op::Rename | Op::Chmod | Op::Chown, Some(src), None) => src,
        (Op::Mkdir | Op::NewFile, None, Some(dst)) => dst,
        _ => return None,
    };
    (place.kind != "local")
        .then_some(place.host.as_deref())
        .flatten()
}

pub fn cannot(entry: &Entry) -> Option<Cannot> {
    let remote = |p: &Option<Place>| p.as_ref().is_some_and(|p| p.kind != "local");
    let identified = || {
        let mut did = entry.items.iter().filter(|i| i.did());
        did.any(|i| i.dev.is_some() && i.ino.is_some())
    };
    let there = || server_host(entry).is_some() && identified();
    match entry.op {
        // (a download's copy is here, an upload's on the server)
        Op::Copy if remote(&entry.dst) && !there() => Some(Cannot::Server),
        // (a move on a server needs what it was, as an upload does, and
        // which folder it came from)
        Op::Move if server_host(entry).is_some() && !(identified() && entry.src_id.is_some()) => {
            Some(Cannot::Server)
        }
        Op::Delete => Some(Cannot::Permanent),
        // (a recipe that copies has records of its own for what it copied)
        Op::Recipe => Some(Cannot::Recipe),
        Op::Plugin => Some(Cannot::Plugin),
        op if op != Op::Copy
            && (remote(&entry.src) || remote(&entry.dst))
            && server_host(entry).is_none() =>
        {
            Some(Cannot::Server)
        }
        Op::Purge => Some(Cannot::Permanent),
        _ if entry.back() == Back::Yes => Some(Cannot::AlreadyUndone),
        _ if !entry.wrote() => Some(Cannot::Nothing),
        Op::Chmod | Op::Chown if entry.items.iter().all(|i| !i.did() || i.recursive) => {
            Some(Cannot::Recursive)
        }
        _ => None,
    }
}

/// Could this item be undone, as far as the record itself tells?
fn told_enough(entry: &Entry, item: &Item, trash_view: bool) -> bool {
    let same = item.dev.is_some() && item.ino.is_some();
    let known = match entry.op {
        Op::Chmod => same && item.mode_was.is_some() && item.mode_now.is_some(),
        Op::Chown => same && item.owner_was.is_some() && item.owner_now.is_some(),
        Op::Trash => trash_view && item.trash_id.is_some() && item.trashed_at.is_some(),
        _ => item.dev.is_some() && item.ino.is_some() && item.mtime.is_some(),
    };
    let replaced = stays_replaced(entry, item);
    // (a folder without counts is left as it is)
    let uncounted = matches!(entry.op, Op::Copy | Op::Restore)
        && item.size.is_none()
        && (item.files.is_none() || item.bytes.is_none());
    let replaced = replaced || replace_unknown(entry);
    item.ok() && !item.merged && !replaced && !item.recursive && !uncounted && known
}

/// It replaced something, and that keeps it where it is: a copy would not
/// bring the old one back, nor would a move on a server.
fn stays_replaced(entry: &Entry, item: &Item) -> bool {
    let server_move = entry.op == Op::Move && server_host(entry).is_some();
    item.overwritten && (entry.op == Op::Copy || server_move)
}

#[cfg(test)]
thread_local! {
    /// How many states this thread worked out.
    pub(crate) static STATES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Cheap: no file is looked at.
pub fn state(entry: &Entry, trash_view: bool) -> State {
    #[cfg(test)]
    STATES.with(|n| n.set(n.get() + 1));
    match cannot(entry) {
        Some(Cannot::AlreadyUndone) => return State::Undone,
        Some(_) => return State::Cannot,
        None => {}
    }
    if entry.back() == Back::Partly {
        return State::PartlyUndone;
    }
    if entry.op == Op::Trash && !trash_view && entry.items.iter().any(Item::ok) {
        return State::Finder;
    }
    let did = || entry.items.iter().filter(|i| i.did());
    let can = did().filter(|i| told_enough(entry, i, trash_view)).count();
    if can == 0 {
        State::Cannot
    } else if can == did().count() && entry.items_truncated == 0 {
        State::CanUndo
    } else {
        State::Partly
    }
}

/// Is `to` only another spelling of the case of `from`, on a drive that takes
/// them for one?
fn same_entry(disk: &dyn Disk, from: &Path, to: &Path) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_lowercase());
    let id = |p: &Path| disk.look(p).ok().flatten().and_then(|f| f.id);
    from.parent() == to.parent()
        && name(from) == name(to)
        && id(from).is_some()
        && id(from) == id(to)
}

/// Is what is at the item's place now still what the record saw?
fn check_there(op: Op, item: &Item, now: &Path, disk: &dyn Disk) -> Result<(), Why> {
    let (Some(dev), Some(ino), Some(mtime)) = (item.dev, item.ino, item.mtime) else {
        return Err(Why::NoIdentity);
    };
    let found = disk
        .look(now)
        .map_err(|e| Why::Unreadable(e.to_string()))?
        .ok_or(Why::Gone)?;
    if found.id != Some((dev, ino)) {
        return Err(Why::OtherFile);
    }
    let kind = match op {
        Op::Mkdir => found.dir,
        Op::NewFile => found.file,
        _ => true,
    };
    if !kind {
        return Err(Why::OtherFile);
    }
    let unread = |e: io::Error| Why::Unreadable(e.to_string());
    if matches!(op, Op::Mkdir | Op::NewFile) && !disk.empty(now, &found).map_err(unread)? {
        return Err(Why::NotEmpty);
    }
    let size = match item.size {
        // (a link has a size in the mark of a move and none when looked at)
        Some(size) => found.dir || (found.file && found.len != size),
        None => false,
    };
    if size || found.mtime != Some(mtime) {
        return Err(Why::Changed);
    }
    Ok(())
}

/// Is it still the item that was changed, with the value the change left?
/// Its content may be another by now. `server`: it is on a server, where
/// times are too coarse to tell, and a link is never changed.
fn check_perm(op: Op, item: &Item, now: &Path, disk: &dyn Disk, server: bool) -> Result<(), Why> {
    let (Some(dev), Some(ino)) = (item.dev, item.ino) else {
        return Err(Why::NoIdentity);
    };
    let found = disk
        .look(now)
        .map_err(|e| Why::Unreadable(e.to_string()))?
        .ok_or(Why::Gone)?;
    if found.id != Some((dev, ino)) {
        return Err(Why::OtherFile);
    }
    if op == Op::Chown {
        let (Some(was), Some(left)) = (item.owner_was, item.owner_now) else {
            return Err(Why::Partial);
        };
        if server && found.link {
            return Err(Why::IsLink);
        }
        if found.owner != left {
            return Err(Why::Changed);
        }
        if !disk.may_give(was.0, left.0) {
            return Err(Why::NeedsRoot);
        }
    } else {
        let (Some(_), Some(left)) = (item.mode_was, item.mode_now) else {
            return Err(Why::Partial);
        };
        if server && found.link {
            return Err(Why::IsLink);
        }
        if found.link || found.mode != left {
            return Err(Why::Changed);
        }
        // (they run a file as another: only on what has not been touched)
        let set_id = item.mode_was.is_some_and(|was| was & 0o6000 != 0);
        if set_id && server {
            return Err(Why::SetIdThere);
        }
        let untouched = (found.mtime, found.ctime) == (item.mtime, item.ctime);
        if set_id && !untouched {
            return Err(Why::SetId);
        }
    }
    Ok(())
}

fn check_trashed(item: &Item, was: &Path, disk: &dyn Disk, bin: &Bin) -> Result<(), Why> {
    let list = match bin {
        Bin::NoView => return Err(Why::UseFinder),
        Bin::Unreadable(e) => return Err(Why::Unreadable(e.clone())),
        Bin::Listed(list) => list,
    };
    let (Some(id), Some(at)) = (&item.trash_id, item.trashed_at) else {
        return Err(Why::NoTrashEntry);
    };
    let id = id.os();
    if !list
        .iter()
        .any(|t| t.id == id && t.time_deleted == at && t.original_path() == was)
    {
        return Err(Why::TrashGone);
    }
    match disk.look(was) {
        Ok(None) => Ok(()),
        Ok(Some(_)) => Err(Why::Taken),
        Err(e) => Err(Why::Unreadable(e.to_string())),
    }
}

/// What trashing a copy needs on top of [`check_there`]: it is not the
/// source, it is not reached through a link, and a folder holds what the copy
/// counted. `true`: nothing is at the source's place any more.
fn check_copy(
    entry: &Entry,
    item: &Item,
    now: &Path,
    was: &Path,
    disk: &dyn Disk,
) -> Result<bool, Why> {
    let look = |p: &Path| disk.look(p).map_err(|e| Why::Unreadable(e.to_string()));
    let found = look(now)?.ok_or(Why::Gone)?;
    let mut gone = false;
    // (of a download, the source is a path of the server)
    if entry.src.as_ref().is_some_and(|p| p.kind == "local") {
        let source = look(was)?;
        gone = source.is_none();
        if now == was || source.is_some_and(|s| s.id.is_some() && s.id == found.id) {
            return Err(Why::SameAsSource);
        }
    }
    parents(now, disk)?;
    check_counted(item, now, &found, disk)?;
    Ok(gone)
}

/// What undoing a change of permissions or of the owner does to `item`, which
/// still has what the change left. Blocking (the names of users, here only:
/// those of a server are numbers).
fn value_back(op: Op, item: &Item, server: bool) -> Option<String> {
    if op == Op::Chown {
        let shown = |(user, group): (u32, u32)| match server {
            true => format!("{user}:{group}"),
            false => format!("{}:{group}", crate::panel::owner_for(user)),
        };
        return Some(format!(
            "{} → {}",
            shown(item.owner_now?),
            shown(item.owner_was?)
        ));
    }
    Some(format!("{:04o} → {:04o}", item.mode_now?, item.mode_was?))
}

/// A folder holds what was counted when it arrived, and is the same one
/// after it has been counted again.
fn check_counted(item: &Item, now: &Path, found: &Found, disk: &dyn Disk) -> Result<(), Why> {
    if !found.dir {
        return Ok(());
    }
    let unread = |e: io::Error| Why::Unreadable(e.to_string());
    let (Some(files), Some(bytes)) = (item.files, item.bytes) else {
        return Err(Why::MaybeChanged);
    };
    if disk.count(now, &|| false).map_err(unread)? != (files, bytes) {
        return Err(Why::MaybeChanged);
    }
    let after = disk.look(now).map_err(unread)?.ok_or(Why::Gone)?;
    if (after.id, after.mtime) != (found.id, found.mtime) {
        return Err(Why::MaybeChanged);
    }
    Ok(())
}

/// A restored item is trashed only as it was restored.
fn check_restored(item: &Item, now: &Path, disk: &dyn Disk) -> Result<(), Why> {
    parents(now, disk)?;
    let unread = |e: io::Error| Why::Unreadable(e.to_string());
    let found = disk.look(now).map_err(unread)?.ok_or(Why::Gone)?;
    check_counted(item, now, &found, disk)
}

/// A download recorded by a version that did not always say what it replaced.
fn replace_unknown(entry: &Entry) -> bool {
    entry.op == Op::Copy
        && !entry.knows_replaced
        && entry.src.as_ref().is_some_and(|p| p.kind == "remote")
}

/// A disk that keeps what it counted, and does not walk a folder again while
/// it is the same one, modified at the same time.
struct Kept<'a> {
    disk: &'a dyn Disk,
    counts: RefCell<Counts>,
    stop: &'a dyn Fn() -> bool,
}

impl<'a> Kept<'a> {
    fn new(disk: &'a dyn Disk, counts: Counts, stop: &'a dyn Fn() -> bool) -> Self {
        Kept {
            disk,
            counts: RefCell::new(counts),
            stop,
        }
    }
}

impl Disk for Kept<'_> {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        self.disk.look(path)
    }

    fn folder(&self, path: &Path) -> io::Result<Option<bool>> {
        self.disk.folder(path)
    }

    fn may_give(&self, was: u32, now: u32) -> bool {
        self.disk.may_give(was, now)
    }

    fn target(&self, path: &Path) -> io::Result<Option<Found>> {
        self.disk.target(path)
    }

    fn empty(&self, path: &Path, found: &Found) -> io::Result<bool> {
        self.disk.empty(path, found)
    }

    fn count(&self, path: &Path, stop: &dyn Fn() -> bool) -> io::Result<(u64, u64)> {
        let found = self.disk.look(path)?;
        let stamp = found.map_or((None, None), |f| (f.id, f.mtime));
        if let Some((then, held)) = self.counts.borrow().get(path)
            && *then == stamp
        {
            return Ok(*held);
        }
        let held = self.disk.count(path, &|| stop() || (self.stop)())?;
        self.counts
            .borrow_mut()
            .insert(path.to_path_buf(), (stamp, held));
        Ok(held)
    }
}

/// Did one of the records made after take `now` (or a folder above it) away?
/// `host`: the server `now` is on.
fn moved_later(later: &[Entry], host: Option<&str>, now: &Path) -> bool {
    use Op::*;
    !now.as_os_str().is_empty()
        && later
            .iter()
            .filter(|e| matches!(e.op, Move | Rename | BatchRename | Trash | Delete))
            .filter(|e| {
                let there = |p: &Place| match host {
                    None => p.kind == "local",
                    Some(_) => p.host.as_deref() == host,
                };
                e.src.as_ref().is_some_and(there)
            })
            .any(|e| {
                e.items
                    .iter()
                    .filter(|i| i.did() && e.item_back(i) != Back::Yes)
                    .any(|i| now.starts_with(e.original(i)))
            })
}

/// The folders that have to be made again for `was` to be there, the
/// outermost first; `Err`: one on the way is a link, which would carry the
/// item elsewhere.
fn parents(was: &Path, disk: &dyn Disk) -> Result<Vec<PathBuf>, Why> {
    let mut make = Vec::new();
    for folder in was.ancestors().skip(1) {
        if folder.as_os_str().is_empty() {
            break;
        }
        match disk.folder(folder) {
            Ok(Some(true)) => return Err(Why::LinkParent),
            Ok(Some(false)) => {}
            Ok(None) => make.push(folder.to_path_buf()),
            Err(e) => return Err(Why::Unreadable(e.to_string())),
        }
    }
    make.reverse();
    Ok(make)
}

/// What undoing `entry` would do now. `later`: the records made after it.
/// `only`: no other item may be moved. Ask [`cannot`] first.
pub fn plan(
    entry: &Entry,
    later: &[Entry],
    disk: &dyn Disk,
    bin: &Bin,
    only: Option<&HashSet<usize>>,
) -> Plan {
    // (an upload has two sides, and this one disk: nothing here is known)
    if server::is_upload(entry) {
        return server::plan_upload(entry, later, disk, &server::ServerDisk::default(), only);
    }
    let never = || false;
    let disk = &Kept::new(disk, Counts::default(), &never);
    let host = server_host(entry);
    let server = host.is_some();
    let mut rows = Vec::new();
    for (index, item) in entry.items.iter().enumerate().filter(|(_, i)| i.did()) {
        let was = entry.original(item);
        let now = entry.current(item).unwrap_or_default();
        let checked = match entry.item_back(item) {
            Back::Yes => Err(Why::AlreadyUndone),
            _ if only.is_some_and(|o| !o.contains(&index)) => Err(Why::ChangedSince),
            Back::Partly => Err(Why::Partial),
            Back::No if item.result == PARTIAL => Err(Why::Partial),
            Back::No if item.merged => Err(Why::Merged),
            Back::No if stays_replaced(entry, item) => Err(Why::Overwritten),
            Back::No if replace_unknown(entry) => Err(Why::ReplaceUnknown),
            Back::No if entry.op == Op::Trash => check_trashed(item, &was, disk, bin),
            Back::No if item.recursive => Err(Why::Recursive),
            Back::No if matches!(entry.op, Op::Chmod | Op::Chown) => {
                check_perm(entry.op, item, &now, disk, server)
            }
            Back::No => check_there(entry.op, item, &now, disk),
        };
        let mut source_gone = false;
        let checked = checked.and_then(|()| match entry.op {
            Op::Move if server => server::old_folder(entry, item, &was, disk).map(|()| Vec::new()),
            Op::Move | Op::Trash => parents(&was, disk),
            Op::Copy => check_copy(entry, item, &now, &was, disk).map(|gone| {
                source_gone = gone;
                Vec::new()
            }),
            // (reached through a link, it may be another's)
            Op::Restore => check_restored(item, &now, disk).map(|()| Vec::new()),
            Op::Chmod | Op::Chown if !server => parents(&now, disk).map(|_| Vec::new()),
            _ => Ok(Vec::new()),
        });
        let (skip, make) = match checked {
            Ok(make) => (None, make),
            Err(why) => (Some(why), Vec::new()),
        };
        let perm = skip.is_none() && matches!(entry.op, Op::Chmod | Op::Chown);
        rows.push(Row {
            index,
            source_gone,
            value: perm.then(|| value_back(entry.op, item, server)).flatten(),
            name: item.name.shown(),
            later: moved_later(later, host, &now),
            size: item.size.or(item.bytes),
            now,
            was,
            skip,
            make,
        });
    }
    if matches!(entry.op, Op::Move | Op::Rename | Op::BatchRename) {
        free_places(&mut rows, disk);
    }
    Plan {
        rows,
        unnamed: entry.items_truncated,
        counted: disk.counts.borrow().clone(),
    }
}

/// Skip what cannot go back because something is at its old place. A name
/// another item of the same undo leaves is free (a swap, a chain), so this
/// goes on until nothing changes.
fn free_places(rows: &mut [Row], disk: &dyn Disk) {
    let taken: Vec<Option<Why>> = rows
        .iter()
        .map(|r| match disk.look(&r.was) {
            _ if r.skip.is_some() => None,
            Ok(None) => None,
            Ok(Some(_)) if same_entry(disk, &r.now, &r.was) => None,
            Ok(Some(_)) => Some(Why::Taken),
            Err(e) => Some(Why::Unreadable(e.to_string())),
        })
        .collect();
    loop {
        let leaving: HashSet<PathBuf> = rows
            .iter()
            .filter(|r| r.skip.is_none())
            .map(|r| r.now.clone())
            .collect();
        let mut changed = false;
        for (row, taken) in rows.iter_mut().zip(&taken) {
            if taken.is_some() && row.skip.is_none() && !leaving.contains(&row.was) {
                row.skip.clone_from(taken);
                changed = true;
            }
        }
        if !changed {
            return;
        }
    }
}

#[cfg(test)]
#[path = "journal_undo_tests.rs"]
mod journal_undo_tests;
