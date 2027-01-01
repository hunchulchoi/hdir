//! Pure filesystem operations (copy / move / mkdir / rename / trash). No UI.

use crate::durable::{self, Disk, Unflushed};
use crate::job_window::Mark;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

#[cfg(unix)]
use crate::platform::open_src_dir;
use crate::platform::{
    DirFd, SrcKind, create_private_dir, create_private_file, create_symlink, is_cross_device,
    is_link_refused, is_symlink_privilege_error, is_unsupported, open_src_file, read_src_link,
    remove_link, rename_noreplace_os, rename_replace, same_file, set_dir_modified, src_kind,
    truncated_name,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictAction {
    Overwrite,
    Skip,
    Cancel,
}

pub trait OpControl {
    fn on_progress(&mut self, bytes_done_delta: u64, current: &Path);
    fn on_file_done(&mut self, _path: &Path) {}
    /// A top-level source finished (moved, copied or skipped).
    fn on_item_done(&mut self, _src: &Path) {}
    /// A line of the job window that `on_file_done` does not give: a skip, a
    /// failure, a rename that moved a whole item.
    fn on_line(&mut self, _mark: Mark, _path: &Path) {}
    /// What was copied is being made permanent (`true`), or is (`false`).
    fn on_flushing(&mut self, _on: bool) {}
    /// Sources on a server are being deleted, the `n`th of `of`; `None`: done.
    fn on_deleting(&mut self, _progress: Option<(usize, usize)>) {}
    fn is_cancelled(&self) -> bool;
    /// The flag behind `is_cancelled`, for a read that cannot ask while it
    /// runs.
    fn stop_flag(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicBool>> {
        None
    }
    fn on_conflict(&mut self, dest: &Path) -> ConflictAction;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub files: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpOutcome {
    Done,
    Cancelled,
    Failed(String),
}

/// What became of particular top-level sources, for the journal.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tops {
    /// Some of it arrived, or is gone, and not all.
    pub partly: Vec<PathBuf>,
    /// A folder that went into one that was there.
    pub merged: Vec<PathBuf>,
    /// It replaced a file (or a link) that was there.
    pub replaced: Vec<PathBuf>,
    /// What a transfer put on a server, by its source: for the record
    /// ([`crate::transfer::note_landed`]).
    pub landed: Vec<(PathBuf, crate::journal_undo::Found)>,
    /// The folder a move within a server took its items from, by device and
    /// inode.
    pub left: Option<(u64, u64)>,
}

impl Tops {
    pub fn extend(&mut self, more: Tops) {
        self.partly.extend(more.partly);
        self.merged.extend(more.merged);
        self.replaced.extend(more.replaced);
        self.landed.extend(more.landed);
        self.left = self.left.or(more.left);
    }
}

/// What a copy/move did, even when it did not finish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpReport {
    pub outcome: OpOutcome,
    /// Exactly what was relocated: `(src, dest)`. A directory merged into an
    /// existing one records its children, not the directory.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// What each of `moved` was right after it arrived.
    pub marks: crate::mark::Marks,
    /// Destination files that were replaced.
    pub overwritten: usize,
    /// Entries not processed (conflict skip, special files).
    pub skipped: usize,
    /// Top-level sources fully copied / moved.
    pub copied: usize,
    /// Top-level sources only partly moved (special files skipped); the source stays.
    pub partial: usize,
    /// Source directories removed after being merged into an existing one
    /// (so undo can recreate them).
    pub removed_dirs: Vec<PathBuf>,
    /// Non-fatal problems, e.g. a merged source directory that could not be removed.
    pub warnings: Vec<String>,
    /// Top-level sources that were fully copied / moved (not skipped, not partial).
    pub done_sources: Vec<PathBuf>,
    /// A flush failed or was given up: what was copied may not be on the disk.
    pub not_on_disk: bool,
    /// Rows a folder compare skipped because they changed after it ran.
    pub changed: usize,
    /// Items left undone that no warning names, one line each.
    pub unfinished: Vec<String>,
    /// What a permanent delete could not delete for lack of rights
    /// (HDIR-429).
    pub denied: Option<Box<crate::sudo_delete::Denied>>,
    pub tops: Tops,
}

impl OpReport {
    pub fn failed(msg: impl Into<String>) -> Self {
        Self {
            outcome: OpOutcome::Failed(msg.into()),
            moved: vec![],
            marks: Default::default(),
            overwritten: 0,
            skipped: 0,
            copied: 0,
            partial: 0,
            removed_dirs: vec![],
            warnings: vec![],
            done_sources: vec![],
            changed: 0,
            unfinished: vec![],
            denied: None,
            not_on_disk: false,
            tops: Tops::default(),
        }
    }
}

#[derive(Default)]
struct Acc {
    moved: Vec<(PathBuf, PathBuf)>,
    marks: crate::mark::Marks,
    overwritten: usize,
    skipped: usize,
    copied: usize,
    partial: usize,
    removed_dirs: Vec<PathBuf>,
    warnings: Vec<String>,
    /// Copies that arrived without some extended attributes or ACLs that
    /// matter ([`crate::platform::MetaCopy`]): a move keeps such a source.
    lossy: usize,
    /// Directories this operation created itself (the only ones it may delete
    /// when rolling back).
    created: Vec<PathBuf>,
    done_sources: Vec<PathBuf>,
    tops: Tops,
    /// Entries that have arrived so far: files, links, folders made and
    /// items renamed.
    landed: usize,
    /// Folders so far whose items went into one that was there.
    joined: usize,
    /// The innermost source an error came from.
    failed_at: Option<PathBuf>,
    /// See [`OpReport::unfinished`].
    unfinished: Vec<String>,
    /// The top item being worked on.
    top: Option<PathBuf>,
    disk: DiskRef,
    /// Written and not yet known to be on the disk.
    unflushed: Unflushed,
    /// Sources of a move to another disk, copied, to delete after a flush.
    pending: Vec<Pending>,
    /// Top items with a source that stayed after its copy.
    left: HashSet<PathBuf>,
    /// The entries copied, while a move copies.
    manifest: Option<Vec<Copied>>,
    /// Copies a flush could not reach.
    missed: HashSet<PathBuf>,
    /// See [`OpReport::not_on_disk`].
    not_on_disk: bool,
}

struct DiskRef(Arc<dyn Disk>);

impl Default for DiskRef {
    fn default() -> Self {
        DiskRef(durable::disk())
    }
}

struct Pending {
    src: PathBuf,
    dest: PathBuf,
    top: PathBuf,
    /// What was copied, a folder after what is in it: only that is deleted.
    copied: Vec<Copied>,
}

/// One entry a move copied.
struct Copied {
    src: PathBuf,
    dest: PathBuf,
    was: Was,
}

/// What the source was when it was copied.
#[derive(PartialEq, Eq)]
enum Was {
    File(Stamp),
    Link(Stamp),
    Dir(FileId),
}

/// Which file it is (unix).
type FileId = Option<(u64, u64)>;

/// No change time: deleting one of two hard links changes the other's.
#[derive(PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    id: FileId,
}

fn file_id(m: &fs::Metadata) -> FileId {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

fn stamp(m: &fs::Metadata) -> Stamp {
    Stamp {
        len: m.len(),
        modified: m.modified().ok(),
        id: file_id(m),
    }
}

/// Every folder from `root` down to the one holding `path` is a real folder,
/// not a link that took its place.
fn folders_real(root: &Path, path: &Path) -> bool {
    // Windows: below a folder a name such as `a.` is spelled `\\?\…`
    let exact_root = crate::platform::exact(root);
    let at_root = |p: &Path| p == root || cfg!(windows) && crate::platform::exact(p) == exact_root;
    let mut p = path;
    while !at_root(p) {
        let Some(up) = p.parent() else {
            return false;
        };
        if !is_real_dir(up) {
            return false;
        }
        p = up;
    }
    true
}

/// `path` from the folder `base` it is in, however each is spelled.
fn below(base: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(rest) = path.strip_prefix(base) {
        return Some(rest.to_path_buf());
    }
    if !cfg!(windows) {
        return None;
    }
    let (base, path) = (
        crate::platform::shown_path(base),
        crate::platform::shown_path(path),
    );
    path.strip_prefix(base).ok().map(Path::to_path_buf)
}

/// `path`, noted below `from`, as named below `to`.
fn renamed(path: &Path, from: &Path, to: &Path) -> PathBuf {
    match below(from, path) {
        Some(rest) if !rest.as_os_str().is_empty() => crate::platform::exact(&to.join(rest)),
        _ => to.to_path_buf(),
    }
}

/// Why an entry of a source stayed; the worst first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// An error: it could not be deleted, or not even be looked at.
    NotDeleted,
    /// Its copy is not what was written, or a flush could not reach it.
    Unconfirmed,
    Changed,
    /// Deleting it would take the user's `._` file, not safely copied.
    Paired,
    /// There is no copy of it.
    New,
}

impl Why {
    const ALL: [Why; 5] = [
        Why::NotDeleted,
        Why::Unconfirmed,
        Why::Changed,
        Why::Paired,
        Why::New,
    ];

    fn said(self, count: usize, names: &str) -> String {
        match self {
            Why::NotDeleted => crate::tr!(
                "삭제 실패 {count}개: {names}",
                "{count} could not be deleted: {names}"
            ),
            Why::Unconfirmed => crate::tr!(
                "복사본 확인 못함 {count}개: {names}",
                "{count} with an unconfirmed copy: {names}"
            ),
            Why::Changed => crate::tr!(
                "복사 뒤 바뀜 {count}개: {names}",
                "{count} changed since the copy: {names}"
            ),
            Why::Paired => crate::tr!(
                "._ 파일이 함께 지워져 남김 {count}개: {names}",
                "{count} whose ._ file would go with it: {names}"
            ),
            Why::New => crate::tr!(
                "복사 뒤 새로 생김 {count}개: {names}",
                "{count} new since the copy: {names}"
            ),
        }
    }
}

/// How many entries, and the first of their names.
#[derive(Default)]
struct Named {
    count: usize,
    names: Vec<String>,
}

impl Named {
    const NAMES: usize = 3;

    fn add(&mut self, name: &str) {
        self.count += 1;
        if self.names.len() < Self::NAMES {
            self.names.push(name.to_string());
        }
    }

    /// The first `at_most` names, `…` for the rest.
    fn list(&self, at_most: usize) -> String {
        let shown = &self.names[..self.names.len().min(at_most)];
        let more = if self.count > shown.len() {
            ", …"
        } else {
            ""
        };
        format!("{}{more}", shown.join(", "))
    }
}

/// What stayed of a source after [`delete_copied`]: entries (folders only
/// when empty).
#[derive(Default)]
struct Stayed {
    all: Named,
    /// By [`Why::ALL`].
    why: [Named; 5],
    /// A delete failed (not: was refused because the entry is new or changed).
    failed: bool,
    /// Something is left that is not a new or changed [`system_file`].
    other: bool,
}

impl Stayed {
    /// Each reason with its count and names; one name each when there are
    /// several reasons.
    fn said(&self) -> String {
        let several = self.why.iter().filter(|n| n.count > 0).count() > 1;
        let at_most = if several { 1 } else { Named::NAMES };
        let parts: Vec<String> = Why::ALL
            .iter()
            .zip(&self.why)
            .filter(|(_, n)| n.count > 0)
            .map(|(why, n)| why.said(n.count, &n.list(at_most)))
            .collect();
        // the source went away meanwhile
        if parts.is_empty() {
            return crate::i18n::t("0개", "nothing").to_string();
        }
        parts.join(" · ")
    }

    /// What is left of the folder is only what the system writes by itself.
    fn only_system_files(&self) -> bool {
        self.all.count > 0 && !self.failed && !self.other
    }

    /// The warning of a move about its source `src`.
    fn warning(&self, src: &Path) -> String {
        let folder = is_real_dir(src);
        let src = crate::platform::shown(src);
        if self.all.count == 0 {
            return crate::tr!(
                "{src}: 원본이 그사이 사라짐",
                "{src}: the source went away meanwhile"
            );
        }
        if folder && self.only_system_files() {
            let count = self.all.count;
            let names = self.all.list(Named::NAMES);
            return crate::tr!(
                "{src}: 시스템이 만든 파일만 원본에 남김 (나머지는 옮김), {count}개: {names}",
                "{src}: only system files are left in the source (the rest has been moved), {count} item(s): {names}"
            );
        }
        let what = self.said();
        if self.failed {
            crate::tr!(
                "원본 일부 정리 실패: {src} (남음 {what})",
                "Could not clean up all of {src} (left {what})"
            )
        } else {
            crate::tr!(
                "{src}: 원본에 남김, {what}",
                "{src}: left in the source, {what}"
            )
        }
    }
}

/// Why the source folder `src` of a merge stayed, after `e` from removing it.
fn folder_kept(src: &Path, e: &io::Error) -> String {
    let mut left = Named::default();
    if e.kind() == io::ErrorKind::DirectoryNotEmpty
        && let Ok(entries) = fs::read_dir(src)
    {
        let mut names: Vec<OsString> = entries.flatten().map(|e| e.file_name()).collect();
        names.sort();
        for name in crate::apple_double::arrange_in(src, names) {
            left.add(&crate::platform::shown(Path::new(&name)));
        }
    }
    let src = crate::platform::shown(src);
    if left.count == 0 {
        return crate::tr!(
            "{src}: 원본 폴더를 지우지 못함: {e}",
            "{src}: could not remove the source folder: {e}"
        );
    }
    let names = left.list(Named::NAMES);
    crate::tr!(
        "{src}: 비어 있지 않아 원본 폴더를 남김: {names}",
        "{src}: source folder kept, it is not empty: {names}"
    )
}

/// A file the system writes into folders on its own.
fn system_file(path: &Path) -> bool {
    const NAMES: [&str; 4] = [".ds_store", "._.ds_store", "thumbs.db", "desktop.ini"];
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| NAMES.iter().any(|s| n.eq_ignore_ascii_case(s)))
        && fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// `why`: of the entries that were copied and stayed.
fn count_left(path: &Path, root: &Path, why: &HashMap<&Path, Why>, left: &mut Stayed) {
    let mut unreadable = false;
    if is_real_dir(path) {
        match fs::read_dir(path) {
            Ok(entries) => {
                let names = entries.flatten().map(|e| e.file_name()).collect();
                let mut entries = (crate::apple_double::arrange_in(path, names).iter())
                    .map(|n| crate::platform::join_exact(path, n))
                    .collect::<Vec<_>>();
                if !entries.is_empty() {
                    entries.sort();
                    for e in entries {
                        count_left(&e, root, why, left);
                    }
                    return;
                }
            }
            Err(_) => unreadable = true,
        }
    }
    let why = match why.get(path) {
        Some(why) => *why,
        None if unreadable => Why::NotDeleted,
        None => Why::New,
    };
    let base = root.parent().unwrap_or(root);
    let shown = below(base, path).unwrap_or_else(|| path.to_path_buf());
    let name = crate::platform::shown(&shown);
    left.all.add(&name);
    left.why[why as usize].add(&name);
    left.other |= !matches!(why, Why::Changed | Why::New) || !system_file(path);
}

/// The source is still what it was when copied.
fn same_as_copied(c: &Copied, now: &fs::Metadata) -> bool {
    let kind = now.file_type();
    match &c.was {
        Was::File(s) => kind.is_file() && stamp(now) == *s,
        Was::Link(s) => kind.is_symlink() && stamp(now) == *s,
        Was::Dir(id) => kind.is_dir() && file_id(now) == *id,
    }
}

/// The copy of `c` below `dest` is as it was written.
fn copy_there(dest: &Path, c: &Copied, missed: &HashSet<PathBuf>) -> bool {
    folders_real(dest, &c.dest)
        && !missed.contains(&c.dest)
        && fs::symlink_metadata(&c.dest).is_ok_and(|m| match &c.was {
            Was::File(s) => m.file_type().is_file() && m.len() == s.len,
            Was::Link(_) => m.file_type().is_symlink(),
            Was::Dir(_) => m.is_dir(),
        })
}

/// Both of the above: nothing is lost when `c` goes.
fn safely_copied(src: &Path, dest: &Path, c: &Copied, missed: &HashSet<PathBuf>) -> bool {
    folders_real(src, &c.src)
        && fs::symlink_metadata(&c.src).is_ok_and(|m| same_as_copied(c, &m))
        && copy_there(dest, c, missed)
}

/// Delete the source `src` of a move, entry by entry: only what was copied,
/// is still what it was, and has its copy at `dest` as it was written.
/// Folders go by [`crate::platform::remove_empty_dir`], which refuses one that
/// is not empty, so what came in or changed meanwhile stays. An entry whose
/// deletion would take the user's `._` file along ([`crate::apple_double`])
/// stays too, unless that one is safely copied (`elsewhere`: by another part
/// of the move). `Ok`: nothing of `src` stayed.
fn delete_copied(
    src: &Path,
    dest: &Path,
    copied: &[Copied],
    missed: &HashSet<PathBuf>,
    remove: &dyn Fn(&Path) -> io::Result<()>,
    elsewhere: &dyn Fn(&Path) -> bool,
) -> Result<(), Box<Stayed>> {
    let (mut kept, mut failed) = (false, false);
    let mut why = HashMap::new();
    for c in copied {
        // never through a link that took the place of a folder
        if !folders_real(src, &c.src) {
            kept = true;
            why.insert(c.src.as_path(), Why::Changed);
            continue;
        }
        let now = match fs::symlink_metadata(&c.src) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                kept = true;
                why.insert(c.src.as_path(), Why::NotDeleted);
                continue;
            }
        };
        let same = same_as_copied(c, &now);
        if !same || !copy_there(dest, c, missed) {
            kept = true;
            let reason = if same { Why::Unconfirmed } else { Why::Changed };
            why.insert(c.src.as_path(), reason);
            continue;
        }
        let safe = |p: &Path| {
            (copied.iter()).any(|c| c.src == p && safely_copied(src, dest, c, missed))
                || elsewhere(p)
        };
        if crate::apple_double::partner(&c.src).is_some_and(|p| !safe(&p)) {
            kept = true;
            why.insert(c.src.as_path(), Why::Paired);
            continue;
        }
        match remove(&c.src) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => kept = true,
            Err(_) => {
                failed = true;
                why.insert(c.src.as_path(), Why::NotDeleted);
            }
        }
    }
    if !kept && !failed {
        return Ok(());
    }
    let mut left = Stayed {
        failed,
        ..Stayed::default()
    };
    if exists(src) {
        count_left(src, src, &why, &mut left);
    }
    Err(Box::new(left))
}

impl Acc {
    fn batch_is_full(&self) -> bool {
        let (files, bytes) = self.disk.0.batch();
        !self.pending.is_empty()
            && (self.unflushed.files.len().max(self.pending.len()) >= files
                || self.unflushed.bytes >= bytes)
    }

    /// Note what was copied, when a move will delete it.
    fn copied(&mut self, src: &Path, dest: &Path, was: impl FnOnce() -> Was) {
        if let Some(list) = &mut self.manifest {
            list.push(Copied {
                src: src.to_path_buf(),
                dest: dest.to_path_buf(),
                was: was(),
            });
        }
    }

    /// The source of `p` stays, `why`; its copy stays too.
    fn keep_source(&mut self, p: Pending, why: &str) {
        self.warnings
            .push(format!("{}: {why}", crate::platform::shown(&p.src)));
        self.left.insert(p.top);
    }
}

/// The one flush of what an operation wrote ([`durable::settle`]), told to
/// `ctl`. Returns the files it could not reach. `Err(None)`: given up for a
/// cancel. After an `Err` what was written may not be on the disk.
pub(crate) fn flush_written(
    ctl: &mut dyn OpControl,
    disk: Arc<dyn Disk>,
    set: Unflushed,
) -> Result<Vec<PathBuf>, Option<io::Error>> {
    if set.is_empty() {
        return Ok(Vec::new());
    }
    let folder = set.dirs.first().cloned();
    ctl.on_flushing(true);
    let done = durable::settle(disk, set, &|| ctl.is_cancelled());
    ctl.on_flushing(false);
    let error = match done {
        Ok(Some(missed)) => return Ok(missed),
        Ok(None) => None,
        Err(e) => Some(io::Error::new(
            e.kind(),
            crate::tr!(
                "디스크에 쓰지 못함: {e}",
                "Could not write to the disk: {e}"
            ),
        )),
    };
    if let Some(folder) = folder {
        ctl.on_line(Mark::Unsure, &folder);
    }
    Err(error)
}

/// What to tell about the files a flush could not reach. Gone (rolled back)
/// is nothing to tell; a file that is there, or cannot even be looked at, may
/// not be on the disk.
pub(crate) fn missed_warning(missed: &[PathBuf]) -> Option<String> {
    let mut there = missed.iter().filter(|p| match fs::symlink_metadata(p) {
        Ok(m) => m.is_file(),
        Err(e) => e.kind() == io::ErrorKind::PermissionDenied,
    });
    let first = crate::platform::shown(there.next()?);
    let more = there.count();
    if more == 0 {
        return Some(crate::tr!(
            "복사본을 열 수 없어 디스크에 쓰였는지 확인하지 못함: {first}",
            "1 copy could not be opened to be written to the disk: {first}"
        ));
    }
    let count = more + 1;
    Some(crate::tr!(
        "복사본 {count}개를 열 수 없어 디스크에 쓰였는지 확인하지 못함: {first} 외 {more}개",
        "{count} copies could not be opened to be written to the disk: {first} and {more} more"
    ))
}

/// Make everything written so far permanent. `Ok(false)`: a cancel during it.
/// Unless it is `Ok(true)`, no source waiting for it is deleted.
fn flush(ctl: &mut dyn OpControl, acc: &mut Acc) -> io::Result<bool> {
    let set = std::mem::take(&mut acc.unflushed);
    let done = match flush_written(ctl, Arc::clone(&acc.disk.0), set) {
        Ok(missed) => {
            note_missed(acc, missed);
            return Ok(true);
        }
        Err(None) => Ok(false),
        Err(Some(e)) => Err(e),
    };
    acc.not_on_disk = true;
    let why = crate::i18n::t(
        "복사본이 디스크에 다 써졌는지 몰라 원본을 지우지 않음",
        "source kept, the copy may not be on the disk yet",
    );
    for p in std::mem::take(&mut acc.pending) {
        ctl.on_line(Mark::Failed, &p.src);
        acc.keep_source(p, why);
    }
    done
}

fn note_missed(acc: &mut Acc, missed: Vec<PathBuf>) {
    if let Some(w) = missed_warning(&missed) {
        acc.not_on_disk = true;
        acc.warnings.push(w);
    }
    acc.missed.extend(missed);
}

/// Flush, then delete the sources that were waiting for it.
fn settle_moves(ctl: &mut dyn OpControl, r: &Renamer, acc: &mut Acc) -> io::Result<bool> {
    // also with nothing to delete: a partial folder, a cancel
    if !flush(ctl, acc)? {
        return Ok(false);
    }
    let pending = std::mem::take(&mut acc.pending);
    for p in &pending {
        let elsewhere = |path: &Path| {
            pending.iter().any(|q| {
                (q.copied.iter())
                    .any(|c| c.src == path && safely_copied(&q.src, &q.dest, c, &acc.missed))
            })
        };
        let done = delete_copied(
            &p.src,
            &p.dest,
            &p.copied,
            &acc.missed,
            r.remove,
            &elsewhere,
        );
        match done {
            Ok(()) => acc.moved(&p.src, &p.dest),
            // Source cleanup has started: the destination copy may be the only
            // complete one, so it is kept and the leftovers stay. No undo
            // pair is recorded: the source is no longer whole.
            Err(left) => {
                ctl.on_line(Mark::Failed, &p.src);
                acc.warnings.push(left.warning(&p.src));
                acc.left.insert(p.top.clone());
            }
        }
    }
    Ok(true)
}

/// Items [`OpReport::unfinished`] names.
const MAX_UNFINISHED: usize = 100;

/// `src` from the top item being copied, or as it is.
fn shown_from_top(src: &Path, acc: &Acc) -> String {
    let base = acc.top.as_deref().and_then(Path::parent);
    let rel = base.and_then(|b| src.strip_prefix(b).ok()).unwrap_or(src);
    rel.display().to_string()
}

impl Acc {
    fn undone(&mut self, line: String) {
        if self.unfinished.len() < MAX_UNFINISHED {
            self.unfinished.push(line);
        }
    }

    /// The top item `src` was only partly done; `named`: a line of
    /// [`OpReport::unfinished`] says what inside it was not.
    fn partly(&mut self, src: &Path, named: bool) {
        self.partial += 1;
        // unless something inside it was named already
        if !named {
            let name = src.file_name().unwrap_or_default().to_string_lossy();
            let why = crate::i18n::t("일부만 처리됨", "only partly done");
            self.undone(format!("{name}: {why}"));
        }
    }

    /// `src` is at `dest` now. What it is there is looked at right away: a
    /// copy to another drive is a new file.
    fn moved(&mut self, src: &Path, dest: &Path) {
        self.marks.note(dest);
        self.landed += 1;
        self.moved.push((src.to_path_buf(), dest.to_path_buf()));
    }

    fn into_report(self, outcome: OpOutcome) -> OpReport {
        OpReport {
            outcome,
            moved: self.moved,
            marks: self.marks,
            overwritten: self.overwritten,
            skipped: self.skipped,
            copied: self.copied,
            partial: self.partial,
            removed_dirs: self.removed_dirs,
            warnings: self.warnings,
            done_sources: self.done_sources,
            tops: self.tops,
            unfinished: self.unfinished,
            denied: None,
            changed: 0,
            not_on_disk: self.not_on_disk,
        }
    }
}

const CHUNK: usize = 1 << 20;

/// Result of one entry operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Done,
    Skipped,
    /// Moved only in part (special files were skipped); the source stays.
    Partial,
    /// Destination is complete but the source could only be removed in part.
    /// Never roll back: the destination may be the only full copy.
    SourceLeft,
    Cancelled,
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn is_real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
}

pub(crate) fn validate_name(name: &str) -> io::Result<()> {
    // `\` separates components on Windows only; on unix it is an ordinary name character.
    let sep = cfg!(windows) && name.contains('\\');
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\0')
        || sep
    {
        return Err(invalid("invalid file name"));
    }
    // Exactly one plain component, on every platform.
    let mut comps = Path::new(name).components();
    if !matches!(
        (comps.next(), comps.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) {
        return Err(invalid(unusable_name()));
    }
    if cfg!(windows) && !windows_name_ok(name) {
        return Err(invalid(unusable_name()));
    }
    Ok(())
}

fn unusable_name() -> &'static str {
    crate::i18n::t("사용할 수 없는 이름", "Unusable name")
}

/// Windows file-name rules: no `:` (drive-relative paths, alternate data
/// streams), no `<>"|?*`, no control chars, no trailing `.`/space, no reserved
/// device names (also with an extension). Pure, so it is testable everywhere.
pub(crate) fn windows_name_ok(name: &str) -> bool {
    if name
        .chars()
        .any(|c| c.is_control() || ":<>\"|?*".contains(c))
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let up = stem.to_ascii_uppercase();
    let port = up.strip_prefix("COM").or_else(|| up.strip_prefix("LPT"));
    let mut number = port.unwrap_or_default().chars();
    let reserved = matches!(
        up.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || matches!(
        (number.next(), number.next()),
        (Some('1'..='9' | '¹' | '²' | '³'), None)
    );
    !reserved
}

/// Recursive file/byte count. Symlinks count as one file, zero bytes, and are not followed.
pub fn measure(sources: &[PathBuf]) -> io::Result<Totals> {
    Ok(measure_cancellable(sources, &|| false)?.unwrap_or(Totals { files: 0, bytes: 0 }))
}

pub use crate::platform::LIST_POLL;

/// The names in folder `src` (through `dir` when open) to copy or move
/// ([`crate::apple_double::arrange`]), asking `stop`
/// every [`LIST_POLL`] names so Esc works while a huge folder is listed;
/// `None` when it said stop.
pub fn list_names(
    dir: Option<&crate::platform::DirFd>,
    src: &Path,
    stop: &dyn Fn() -> bool,
) -> io::Result<Option<Vec<OsString>>> {
    let out = if let Some(d) = dir {
        d.entries_until(stop)?
    } else {
        let mut out = Vec::new();
        for e in fs::read_dir(src)? {
            if out.len() % LIST_POLL == 0 && stop() {
                return Ok(None);
            }
            out.push(e?.file_name());
        }
        Some(out)
    };
    Ok(out.map(|names| crate::apple_double::arrange_in(src, names)))
}

/// Like [`measure`] but polls `is_cancelled`; `Ok(None)` means cancelled.
pub fn measure_cancellable(
    sources: &[PathBuf],
    is_cancelled: &dyn Fn() -> bool,
) -> io::Result<Option<Totals>> {
    fn walk(p: &Path, t: &mut Totals, stop: &dyn Fn() -> bool) -> io::Result<bool> {
        if stop() {
            return Ok(false);
        }
        let m = fs::symlink_metadata(p)?;
        if m.is_dir() {
            let Some(names) = list_names(None, p, stop)? else {
                return Ok(false);
            };
            for name in names {
                if !walk(&crate::platform::join_exact(p, &name), t, stop)? {
                    return Ok(false);
                }
            }
        } else {
            t.files += 1;
            if m.is_file() {
                t.bytes += m.len();
            }
        }
        Ok(true)
    }
    let mut t = Totals { files: 0, bytes: 0 };
    for s in sources {
        if !walk(s, &mut t, is_cancelled)? {
            return Ok(None);
        }
    }
    Ok(Some(t))
}

/// Canonical path of an entry without following the entry itself if it is a symlink.
fn canon_entry(p: &Path) -> io::Result<PathBuf> {
    let name = p
        .file_name()
        .ok_or_else(|| invalid("path has no file name"))?;
    let parent = match p.parent() {
        Some(x) if !x.as_os_str().is_empty() => x,
        _ => Path::new("."),
    };
    Ok(fs::canonicalize(parent)?.join(name))
}

/// Validate `src` -> `dest_dir` and return the destination path.
fn check_target(src: &Path, dest_dir: &Path) -> io::Result<PathBuf> {
    let name = src
        .file_name()
        .ok_or_else(|| invalid("path has no file name"))?;
    let src_meta = fs::symlink_metadata(src)?;
    let src_c = canon_entry(src)?;
    let dest_c = fs::canonicalize(dest_dir)?.join(name);
    if src_c == dest_c {
        return Err(invalid("source and destination are the same"));
    }
    if src_meta.is_dir() && dest_c.starts_with(&src_c) {
        return Err(invalid("cannot copy a directory into itself"));
    }
    Ok(crate::platform::join_exact(dest_dir, name))
}

fn check_all(sources: &[PathBuf], dest_dir: &Path) -> io::Result<Vec<PathBuf>> {
    sources.iter().map(|s| check_target(s, dest_dir)).collect()
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Unique sibling temp path (`.hdir-tmp-<pid>-<n>-<name>`), name capped to stay under NAME_MAX.
pub(crate) fn temp_sibling(dest: &Path) -> PathBuf {
    sibling_named(dest, "tmp")
}

/// Unique sibling path used to park an existing destination while it is being replaced.
fn backup_sibling(dest: &Path) -> PathBuf {
    sibling_named(dest, "bak")
}

/// Move `dest` aside to a fresh backup name without ever replacing anything.
fn park_aside(dest: &Path) -> io::Result<PathBuf> {
    park_aside_with(dest, &mut || backup_sibling(dest))
}

fn park_aside_with(dest: &Path, next: &mut dyn FnMut() -> PathBuf) -> io::Result<PathBuf> {
    for _ in 0..PARK_ATTEMPTS {
        let b = next();
        match rename_noreplace(dest, &b) {
            Ok(()) => return Ok(b),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        crate::i18n::t("백업 이름을 정하지 못함", "Could not pick a backup name"),
    ))
}

const PARK_ATTEMPTS: usize = 16;

fn sibling_named(dest: &Path, kind: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let name = dest
        .file_name()
        .map(|n| truncated_name(n, 100))
        .unwrap_or_default();
    let mut tmp = OsString::from(format!(".hdir-{kind}-{}-{n}-", std::process::id()));
    tmp.push(name);
    dest.with_file_name(tmp)
}

/// Copy file data to a temp file next to `dest`, then atomically rename over `dest`.
/// `dest` is never touched unless the new content is complete.
///
/// Unless the caller already `approved` replacing `dest`, the final rename never
/// clobbers: a file that appeared meanwhile goes through `on_conflict` again.
#[cfg(all(test, unix))]
fn copy_file(
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    acc: &mut Acc,
    approved: bool,
) -> io::Result<Step> {
    copy_file_in(None, src, dest, ctl, acc, approved)
}

/// [`copy_file`] with the source reached through its open folder `parent`.
fn copy_file_in(
    parent: Option<&DirFd>,
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    acc: &mut Acc,
    approved: bool,
) -> io::Result<Step> {
    // The entry may have been swapped since the lstat: never follow a link and
    // never block on a FIFO (see `open_source`), then trust the handle's metadata only.
    let Some(mut input) = open_src_file(parent, src)? else {
        return skip_changed(src, ctl, acc);
    };
    let meta = &input.metadata()?;
    let mut written = 0u64;
    if !meta.is_file() {
        return skip_changed(src, ctl, acc);
    }
    let tmp = temp_sibling(dest);
    // Private until the data is complete; source permissions are applied below.
    let mut out = create_private_file(&tmp)?;
    let mut buf = vec![0u8; CHUNK];
    let mut meta_copy = crate::platform::MetaCopy::default();
    let res = (|| -> io::Result<bool> {
        loop {
            if ctl.is_cancelled() {
                return Ok(false);
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            written += n as u64;
            ctl.on_progress(n as u64, src);
        }
        // Before the mode: a read-only copy could not take them afterwards.
        meta_copy = crate::platform::copy_xattrs_fd(&input, &out);
        crate::apple_double::forgive(src, &mut meta_copy);
        // Windows access rules (nothing elsewhere)
        if let Err(e) = crate::platform::copy_dacl(src, &tmp) {
            meta_copy.lost.push("DACL".into());
            meta_copy.err.get_or_insert(e);
        }
        out.set_permissions(kept_permissions(meta, meta_copy.acl_lost))?;
        out.set_modified(meta.modified()?)?;
        acc.disk.0.written(&out, dest)?;
        Ok(true)
    })();
    // Windows renames it closed, as ever; it was flushed when written
    let held = if cfg!(windows) {
        drop(out);
        None
    } else {
        Some(out)
    };
    match res {
        Ok(true) => {
            note_meta(dest, &meta_copy, acc);
            let step = place(&tmp, dest, approved, held.as_ref(), ctl, acc)?;
            if step == Step::Done {
                acc.unflushed.file(dest, held.as_ref(), meta.len());
                acc.landed += 1;
                // a file that grew or shrank under the copy no longer matches
                acc.copied(src, dest, || {
                    Was::File(Stamp {
                        len: written,
                        ..stamp(meta)
                    })
                });
                ctl.on_file_done(dest);
                // one huge folder: the list does not grow without end
                if acc.unflushed.len() >= acc.disk.0.within() && !flush(ctl, acc)? {
                    return Ok(Step::Cancelled);
                }
            } else if step == Step::Skipped {
                ctl.on_line(Mark::Skipped, src);
            }
            Ok(step)
        }
        Ok(false) => {
            drop(held);
            let _ = fs::remove_file(&tmp);
            Ok(Step::Cancelled)
        }
        Err(e) => {
            drop(held);
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// The source's permissions for its copy; with an ACL that did not follow,
/// without group and other access (the ACL may have kept them out).
fn kept_permissions(meta: &fs::Metadata, acl_lost: bool) -> fs::Permissions {
    #[cfg(unix)]
    if acl_lost {
        use std::os::unix::fs::PermissionsExt;
        return fs::Permissions::from_mode(meta.permissions().mode() & !0o077);
    }
    let _ = acl_lost;
    meta.permissions()
}

/// Warnings for what the copy at `dest` lacks; a loss that matters is
/// counted so a move keeps its source.
fn note_meta(dest: &Path, m: &crate::platform::MetaCopy, acc: &mut Acc) {
    if !m.lost.is_empty() {
        acc.lossy += 1;
        acc.warnings.push(crate::tr!(
            "{}: 대상이 담지 못한 확장 속성: {}",
            "{}: extended attributes the destination cannot hold: {}",
            crate::platform::shown(dest),
            m.lost.join(", ")
        ));
    } else if let Some(e) = &m.err {
        acc.warnings.push(xattr_warning(dest, e));
    }
    if m.acl_lost {
        acc.warnings.push(crate::tr!(
            "{}: ACL을 옮기지 못해 그룹·기타 권한을 뺐음",
            "{}: the ACL could not follow, group and other permissions removed",
            crate::platform::shown(dest)
        ));
    }
}

fn xattr_warning(dest: &Path, e: &io::Error) -> String {
    crate::tr!(
        "{}: 확장 속성·접근 권한 일부를 복사하지 못함 ({e})",
        "{}: could not copy some extended attributes or permissions ({e})",
        crate::platform::shown(dest)
    )
}

fn skip_changed(src: &Path, ctl: &mut dyn OpControl, acc: &mut Acc) -> io::Result<Step> {
    acc.skipped += 1;
    ctl.on_line(Mark::Skipped, src);
    acc.warnings.push(crate::tr!(
        "{}: 복사 중 파일 종류가 바뀌어 건너뜀",
        "{}: skipped, file type changed during copy",
        crate::platform::shown(src)
    ));
    Ok(Step::Skipped)
}

/// The rename of an approved overwrite. `over` flushes and replaces; where
/// nothing is `there`, `noreplace` is tried first, so what appeared meanwhile
/// is not replaced without the flush. The flag: something was replaced.
fn replace_approved(
    there: bool,
    noreplace: impl FnOnce() -> io::Result<()>,
    over: impl FnOnce() -> io::Result<()>,
) -> (bool, io::Result<()>) {
    if !there {
        match noreplace() {
            Ok(()) => return (false, Ok(())),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return (true, over()),
            // no such rename here: as before, after the flush
            Err(_) => {}
        }
    }
    (there, over())
}

/// Move the finished `tmp` to `dest`. Without `approved`, an existing `dest` is
/// never replaced silently: the user is asked (again). `tmp` is always consumed.
/// `data`: the file written; it gets to the drive before it replaces anything
/// ([`crate::durable::Disk::before_replace`]).
fn place(
    tmp: &Path,
    dest: &Path,
    approved: bool,
    data: Option<&fs::File>,
    ctl: &mut dyn OpControl,
    acc: &mut Acc,
) -> io::Result<Step> {
    let mut replaced = approved && exists(dest);
    let disk = Arc::clone(&acc.disk.0);
    // or a power cut could leave neither the old file nor the new one
    let over = || {
        if let Some(f) = data {
            disk.before_replace(f, dest)?;
        }
        rename_replace(tmp, dest)
    };
    let res = if approved && data.is_none() {
        rename_replace(tmp, dest)
    } else if approved {
        let (did, res) = replace_approved(replaced, || rename_noreplace(tmp, dest), over);
        replaced = did;
        res
    } else {
        match rename_noreplace(tmp, dest) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => match ctl.on_conflict(dest) {
                ConflictAction::Overwrite => {
                    replaced = true;
                    over()
                }
                ConflictAction::Skip => {
                    let _ = remove_link(tmp);
                    acc.skipped += 1;
                    return Ok(Step::Skipped);
                }
                ConflictAction::Cancel => {
                    let _ = remove_link(tmp);
                    return Ok(Step::Cancelled);
                }
            },
            other => other,
        }
    };
    if let Err(e) = res {
        let _ = remove_link(tmp);
        return Err(e);
    }
    if replaced {
        acc.overwritten += 1;
    }
    Ok(Step::Done)
}

/// Create a symlink at `dest` atomically (temp link + rename), see [`place`].
fn copy_symlink(
    parent: Option<&DirFd>,
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    acc: &mut Acc,
    approved: bool,
) -> io::Result<Step> {
    copy_symlink_with(
        src,
        dest,
        ctl,
        acc,
        approved,
        &|p| read_src_link(parent, p),
        &create_symlink,
    )
}

/// [`copy_symlink`] with an injectable link reader and link creator `(target, link, src)`.
fn copy_symlink_with(
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    acc: &mut Acc,
    approved: bool,
    read: &dyn Fn(&Path) -> io::Result<PathBuf>,
    create: &dyn Fn(&Path, &Path, &Path) -> io::Result<()>,
) -> io::Result<Step> {
    let tmp = temp_sibling(dest);
    let seen = fs::symlink_metadata(src).ok().map(|m| stamp(&m));
    if let Err(e) = create(&read(src)?, &tmp, src) {
        if is_symlink_privilege_error(&e) {
            acc.skipped += 1;
            ctl.on_line(Mark::Skipped, src);
            acc.warnings.push(crate::tr!(
                "{}: symlink 생성 권한 없음 (개발자 모드 필요)",
                "{}: no permission to create symlinks (Developer Mode required)",
                crate::platform::shown(src)
            ));
            return Ok(Step::Skipped);
        }
        return Err(e);
    }
    let step = place(&tmp, dest, approved, None, ctl, acc)?;
    if step == Step::Done {
        acc.unflushed.entry(dest);
        acc.landed += 1;
        if let Some(seen) = seen {
            acc.copied(src, dest, || Was::Link(seen));
        }
        ctl.on_file_done(dest);
    } else if step == Step::Skipped {
        ctl.on_line(Mark::Skipped, src);
    }
    Ok(step)
}

/// Put a replaced destination back after a failed/cancelled replacement.
///
/// Only a `dest` this operation created (`acc.created`) is discarded. If `dest`
/// holds anything else, both it and the backup are kept and the error names the
/// backup. The restore itself never clobbers.
fn restore_backup(backup: &Path, dest: &Path, acc: &mut Acc) -> io::Result<()> {
    if exists(dest) {
        if !acc.created.iter().any(|c| c == dest) {
            return Err(io::Error::other(crate::tr!(
                "대상에 다른 항목이 있어 원본을 복원하지 못함. 원본 백업: {}",
                "Could not restore the original: another item is in the way. Original backup: {}",
                crate::platform::shown(backup)
            )));
        }
        let _ = remove_source(dest);
    }
    rename_noreplace(backup, dest).map_err(|e| {
        io::Error::other(crate::tr!(
            "원본 복원 실패: {e}. 원본 백업: {}",
            "Could not restore the original: {e}. Original backup: {}",
            crate::platform::shown(backup)
        ))
    })
}

/// `dir`: the source folder, opened without following links (unix); its
/// entries are reached through it, so swapping `src` (or a folder above it)
/// for a link mid-copy cannot redirect the copy. `None`: path based.
fn copy_dir(
    src: &Path,
    dir: Option<&DirFd>,
    dest: &Path,
    meta: &fs::Metadata,
    ctl: &mut dyn OpControl,
    acc: &mut Acc,
    mut approved: bool,
) -> io::Result<Step> {
    if ctl.is_cancelled() {
        return Ok(Step::Cancelled);
    }
    let mut backup = None;
    let created;
    // what a restore of the replaced file takes back
    let landed_before = acc.landed;
    loop {
        if approved && exists(dest) {
            if is_real_dir(dest) {
                created = false;
                acc.joined += 1;
                break;
            }
            // Park the existing file; it is deleted only once the copy succeeded.
            crate::apple_double::spare(dest)?;
            backup = Some(park_aside(dest)?);
        }
        // Atomic: never adopts a directory that appeared since the conflict check.
        // Private until complete; the source mode is applied after the children.
        match crate::apple_double::spare_new(dest).and_then(|()| create_private_dir(dest)) {
            Ok(()) => {
                acc.created.push(dest.to_path_buf());
                acc.landed += 1;
                acc.unflushed.folder(dest);
                created = true;
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !approved => {
                match ctl.on_conflict(dest) {
                    ConflictAction::Skip => {
                        acc.skipped += 1;
                        ctl.on_line(Mark::Skipped, src);
                        return Ok(Step::Skipped);
                    }
                    ConflictAction::Cancel => return Ok(Step::Cancelled),
                    ConflictAction::Overwrite => approved = true,
                }
            }
            Err(e) => {
                if let Some(b) = &backup {
                    restore_backup(b, dest, acc)?;
                }
                return Err(e);
            }
        }
    }
    let skipped_before = acc.skipped;
    let mut meta_copy = crate::platform::MetaCopy::default();
    let mut run = || -> io::Result<Step> {
        let stop = || ctl.is_cancelled();
        let Some(names) = list_names(dir, src, &stop)? else {
            return Ok(Step::Cancelled);
        };
        for name in names {
            if copy_entry_in(
                dir,
                &crate::platform::join_exact(src, &name),
                &crate::platform::join_exact(dest, &name),
                ctl,
                true,
                false,
                acc,
            )? == Step::Cancelled
            {
                return Ok(Step::Cancelled);
            }
            // folders alone fill the list too
            if acc.unflushed.len() >= acc.disk.0.within() && !flush(ctl, acc)? {
                return Ok(Step::Cancelled);
            }
        }
        if created {
            meta_copy = match dir {
                Some(d) => d.copy_xattrs_to(dest),
                None => crate::platform::copy_xattrs_path(src, dest),
            };
            crate::apple_double::forgive(src, &mut meta_copy);
            let mode = kept_permissions(meta, meta_copy.acl_lost);
            let finish = || {
                set_dir_modified(dest, meta.modified()?)?;
                fs::set_permissions(dest, mode.clone())
            };
            let first = finish();
            // Windows: after the children and the times, which restrictive
            // rules could block; but always, as they may keep others out
            if let Err(e) = crate::platform::copy_dacl(src, dest) {
                meta_copy.lost.push("DACL".into());
                meta_copy.err.get_or_insert(e);
            }
            // or it was the new folder's rules that blocked the times
            if first.is_err() {
                finish()?;
            }
        }
        Ok(Step::Done)
    };
    let mut res = run();
    if matches!(res, Ok(Step::Done)) {
        // again: a flush on the way came before its times and mode
        if created {
            acc.unflushed.dirs.insert(dest.to_path_buf());
        }
        acc.copied(src, dest, || Was::Dir(file_id(meta)));
    }
    note_meta(dest, &meta_copy, acc);
    if let Some(b) = backup {
        if matches!(res, Ok(Step::Done)) && acc.skipped != skipped_before {
            // Incomplete copy: it must not replace the original. Drop it, put the
            // original back and report the item as partial.
            let _ = remove_source(dest);
            acc.created.retain(|c| c != dest);
            restore_backup(&b, dest, acc)?;
            acc.landed = landed_before;
            acc.warnings.push(crate::tr!(
                "{}: 일부 항목을 건너뛰어 복사하지 않고 원본 파일을 유지함",
                "{}: some items were skipped, so the original was kept and not replaced",
                crate::platform::shown(dest)
            ));
            res = Ok(Step::Partial);
        } else if matches!(res, Ok(Step::Done)) {
            // the old file goes only when the folder is on the disk
            match flush(ctl, acc) {
                Ok(true) => {
                    acc.overwritten += 1;
                    let _ = fs::remove_file(&b);
                }
                not => {
                    restore_backup(&b, dest, acc)?;
                    acc.landed = landed_before;
                    res = not.map(|_| Step::Cancelled);
                }
            }
        } else {
            restore_backup(&b, dest, acc)?;
            acc.landed = landed_before;
        }
    }
    res
}

/// Copy one entry. With `prompt`, an existing destination triggers `on_conflict`;
/// `replace_ok` means the caller already approved replacing a file at `dest`.
/// FIFOs, sockets and device files are skipped (never opened).
fn copy_entry(
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    prompt: bool,
    replace_ok: bool,
    acc: &mut Acc,
) -> io::Result<Step> {
    copy_entry_in(None, src, dest, ctl, prompt, replace_ok, acc)
}

/// Why the top-level source `top` failed, with the item that did: one inside
/// it, or `top` itself.
pub(crate) fn failed_why(e: &io::Error, failed_at: Option<&Path>, top: &Path) -> String {
    let why = e.to_string();
    let at = failed_at.unwrap_or(top);
    let base = top.parent().unwrap_or(top);
    let inside = at.strip_prefix(base).unwrap_or(at);
    let says_it = |c: &(dyn std::error::Error + Send + Sync + 'static)| c.is::<CleanupFailed>();
    if e.get_ref().is_some_and(says_it) {
        return why;
    }
    format!("{}: {why}", short_name(&inside.display().to_string()))
}

/// A name or path as a failure tells it: a long one without its middle.
pub(crate) fn short_name(name: &str) -> String {
    crate::dialog::middle(name, 80)
}

/// [`copy_entry`] with `src` reached through its open folder `parent` (only
/// its last component is used then).
fn copy_entry_in(
    parent: Option<&DirFd>,
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    prompt: bool,
    replace_ok: bool,
    acc: &mut Acc,
) -> io::Result<Step> {
    let done = copy_one(parent, src, dest, ctl, prompt, replace_ok, acc);
    if done.is_err() && acc.failed_at.is_none() {
        acc.failed_at = Some(src.to_path_buf());
    }
    done
}

fn copy_one(
    parent: Option<&DirFd>,
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    prompt: bool,
    replace_ok: bool,
    acc: &mut Acc,
) -> io::Result<Step> {
    if ctl.is_cancelled() {
        return Ok(Step::Cancelled);
    }
    let (kind, dev, ino) = src_kind(parent, src)?;
    if kind == SrcKind::Other {
        acc.skipped += 1;
        ctl.on_line(Mark::Skipped, src);
        let why = crate::i18n::t("특수 파일이라 건너뜀", "skipped, special file");
        acc.undone(format!("{}: {why}", shown_from_top(src, acc)));
        return Ok(Step::Skipped);
    }
    let mut approved = replace_ok;
    if prompt && exists(dest) {
        match ctl.on_conflict(dest) {
            ConflictAction::Skip => {
                acc.skipped += 1;
                ctl.on_line(Mark::Skipped, src);
                return Ok(Step::Skipped);
            }
            ConflictAction::Cancel => return Ok(Step::Cancelled),
            ConflictAction::Overwrite => approved = true,
        }
    }
    if kind == SrcKind::Dir {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let Some(dir) = open_src_dir(parent, src)? else {
                return skip_changed(src, ctl, acc);
            };
            let meta = dir.metadata()?;
            // the folder opened must be the one classified a moment ago
            if (meta.dev(), meta.ino()) != (dev, ino) {
                return skip_changed(src, ctl, acc);
            }
            return copy_dir(src, Some(&dir), dest, &meta, ctl, acc, approved);
        }
        #[cfg(not(unix))]
        {
            let _ = (dev, ino);
            let meta = fs::symlink_metadata(src)?;
            return copy_dir(src, None, dest, &meta, ctl, acc, approved);
        }
    }
    if is_real_dir(dest) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "destination is a directory",
        ));
    }
    if kind == SrcKind::Symlink {
        copy_symlink(parent, src, dest, ctl, acc, approved)
    } else {
        copy_file_in(parent, src, dest, ctl, acc, approved)
    }
}

pub fn copy_items(sources: &[PathBuf], dest_dir: &Path, ctl: &mut dyn OpControl) -> OpReport {
    let mut run = CopyRun::default();
    let mut report = run.copy(sources, dest_dir, ctl);
    run.finish(&mut report, ctl);
    report
}

/// Several copies flushed once, at the end of them all.
#[derive(Default)]
pub struct CopyRun {
    unflushed: Unflushed,
}

impl CopyRun {
    /// [`copy_items`] without the flush: [`CopyRun::finish`] has to follow.
    pub fn copy(
        &mut self,
        sources: &[PathBuf],
        dest_dir: &Path,
        ctl: &mut dyn OpControl,
    ) -> OpReport {
        let mut acc = Acc {
            unflushed: std::mem::take(&mut self.unflushed),
            ..Acc::default()
        };
        let outcome = match copy_loop(sources, dest_dir, ctl, &mut acc) {
            Ok(o) => o,
            Err(e) => OpOutcome::Failed(e.to_string()),
        };
        self.unflushed = std::mem::take(&mut acc.unflushed);
        acc.into_report(outcome)
    }

    /// Put what was copied onto the disk, however the copies ended, and say
    /// in `report` when that did not happen.
    pub fn finish(self, report: &mut OpReport, ctl: &mut dyn OpControl) {
        let mut acc = Acc {
            unflushed: self.unflushed,
            ..Acc::default()
        };
        match flush(ctl, &mut acc) {
            Ok(true) => {}
            Ok(false) => {
                if report.outcome == OpOutcome::Done {
                    report.outcome = OpOutcome::Cancelled;
                }
            }
            Err(e) => match report.outcome {
                OpOutcome::Failed(_) => report.warnings.push(e.to_string()),
                _ => report.outcome = OpOutcome::Failed(e.to_string()),
            },
        }
        report.not_on_disk |= acc.not_on_disk;
        report.warnings.append(&mut acc.warnings);
    }
}

/// What an item met at its place: what was there before it was copied or
/// moved, and what came meanwhile.
struct Before {
    there: bool,
    folders: bool,
    landed: usize,
    overwritten: usize,
    joined: usize,
}

impl Before {
    fn of(src: &Path, dest: &Path, acc: &Acc) -> Before {
        let there = exists(dest);
        Before {
            there,
            folders: there && is_real_dir(dest) && is_real_dir(src),
            landed: acc.landed,
            overwritten: acc.overwritten,
            joined: acc.joined,
        }
    }

    /// The item has just been worked on: take in what came after [`Self::of`]
    /// looked. Before the next item, whose counts are not this one's.
    fn met(&mut self, acc: &Acc) {
        self.there |= acc.overwritten > self.overwritten;
        self.folders |= acc.joined > self.joined;
    }

    /// Note in [`Acc::tops`] what became of `src`; `done`: all of it did,
    /// `some`: something of it arrived.
    fn note(&self, src: &Path, done: bool, some: bool, acc: &mut Acc) {
        let partly = !done && some;
        if partly {
            acc.tops.partly.push(src.to_path_buf());
        }
        if !done && !partly {
        } else if self.folders {
            acc.tops.merged.push(src.to_path_buf());
        } else if self.there {
            acc.tops.replaced.push(src.to_path_buf());
        }
    }
}

fn copy_loop(
    sources: &[PathBuf],
    dest_dir: &Path,
    ctl: &mut dyn OpControl,
    acc: &mut Acc,
) -> io::Result<OpOutcome> {
    let dests = check_all(sources, dest_dir)?;
    for (src, dest) in sources.iter().zip(&dests) {
        let skipped_before = acc.skipped;
        let named_before = acc.unfinished.len();
        acc.top = Some(src.clone());
        let mut before = Before::of(src, dest, acc);
        let copied = copy_entry(src, dest, ctl, true, false, acc);
        before.met(acc);
        let step = match copied {
            Ok(step) => step,
            Err(e) => {
                before.note(src, false, acc.landed > before.landed, acc);
                ctl.on_line(Mark::Failed, acc.failed_at.as_deref().unwrap_or(src));
                let why = failed_why(&e, acc.failed_at.as_deref(), src);
                return Ok(OpOutcome::Failed(why));
            }
        };
        let named = acc.unfinished.len() != named_before;
        let done = step == Step::Done && acc.skipped == skipped_before;
        before.note(src, done, acc.landed > before.landed, acc);
        // what landed is known as it is now: later it may be another's
        if step == Step::Done || acc.landed > before.landed {
            acc.marks.note(dest);
        }
        match step {
            Step::Cancelled => return Ok(OpOutcome::Cancelled),
            // A directory whose children were skipped is incomplete.
            Step::Done if acc.skipped != skipped_before => acc.partly(src, named),
            Step::Done => {
                acc.copied += 1;
                acc.done_sources.push(src.clone());
            }
            Step::Partial => acc.partly(src, named),
            Step::Skipped | Step::SourceLeft => {}
        }
        ctl.on_item_done(src);
    }
    Ok(OpOutcome::Done)
}

pub fn move_items(sources: &[PathBuf], dest_dir: &Path, ctl: &mut dyn OpControl) -> OpReport {
    let r = Renamer {
        replace: &rename_replace,
        noreplace: &rename_noreplace,
        remove: &remove_entry,
    };
    move_items_impl(sources, dest_dir, ctl, &r)
}

/// Delete one entry of a moved source; a folder only when it is empty.
#[cfg_attr(windows, allow(clippy::permissions_set_readonly_false))]
fn remove_entry(p: &Path) -> io::Result<()> {
    let remove = || {
        if is_real_dir(p) {
            crate::platform::remove_empty_dir(p)
        } else {
            remove_link(p)
        }
    };
    let done = remove();
    // Windows refuses a read-only one (as `remove_dir_all` did not)
    #[cfg(windows)]
    if done
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
        && let Ok(m) = fs::symlink_metadata(p)
        && !m.file_type().is_symlink()
        && m.permissions().readonly()
    {
        let mut perms = m.permissions();
        perms.set_readonly(false);
        fs::set_permissions(p, perms)?;
        // (one that stays all the same is left as it was)
        return remove().inspect_err(|_| {
            let _ = fs::set_permissions(p, m.permissions());
        });
    }
    done
}

fn remove_source(src: &Path) -> io::Result<()> {
    if is_real_dir(src) {
        fs::remove_dir_all(src)
    } else {
        remove_link(src)
    }
}

type RenameFn<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<()>;

/// The two rename flavors a move needs: overwrite moves replace the destination
/// on purpose, every other move must never clobber anything.
struct Renamer<'a> {
    replace: RenameFn<'a>,
    noreplace: RenameFn<'a>,
    /// Deletes one entry of a source after a cross-device copy.
    remove: &'a dyn Fn(&Path) -> io::Result<()>,
}

/// `rename_fn` is injectable (for both flavors) so failures can be tested.
#[cfg(test)]
fn move_items_with(
    sources: &[PathBuf],
    dest_dir: &Path,
    ctl: &mut dyn OpControl,
    rename_fn: RenameFn,
) -> OpReport {
    let r = Renamer {
        replace: rename_fn,
        noreplace: rename_fn,
        remove: &remove_entry,
    };
    move_items_impl(sources, dest_dir, ctl, &r)
}

/// Like [`move_items_with`] with an injectable source removal.
#[cfg(test)]
fn move_items_with_remove(
    sources: &[PathBuf],
    dest_dir: &Path,
    ctl: &mut dyn OpControl,
    rename_fn: RenameFn,
    remove_fn: &dyn Fn(&Path) -> io::Result<()>,
) -> OpReport {
    let r = Renamer {
        replace: rename_fn,
        noreplace: rename_fn,
        remove: remove_fn,
    };
    move_items_impl(sources, dest_dir, ctl, &r)
}

fn move_items_impl(
    sources: &[PathBuf],
    dest_dir: &Path,
    ctl: &mut dyn OpControl,
    r: &Renamer,
) -> OpReport {
    let mut acc = Acc::default();
    let outcome = match move_loop(sources, dest_dir, ctl, r, &mut acc) {
        Ok(o) => o,
        Err(e) => OpOutcome::Failed(e.to_string()),
    };
    acc.into_report(outcome)
}

fn move_loop(
    sources: &[PathBuf],
    dest_dir: &Path,
    ctl: &mut dyn OpControl,
    r: &Renamer,
    acc: &mut Acc,
) -> io::Result<OpOutcome> {
    let dests = check_all(sources, dest_dir)?;
    // counted once their sources are gone
    let mut ran: Vec<(&PathBuf, Step, bool)> = Vec::new();
    let mut outcome = OpOutcome::Done;
    let order = crate::apple_double::pairs_together(sources);
    let mut went: Option<&Path> = None;
    // each item of which something arrived, with what was there before
    let mut arrived: Vec<(&PathBuf, Before)> = Vec::new();
    for (at, &i) in order.iter().enumerate() {
        let (src, dest) = (&sources[i], &dests[i]);
        let named_before = acc.unfinished.len();
        acc.top = Some(src.clone());
        if took_along(src, dest, went) {
            ran.push((src, Step::Done, false));
            ctl.on_item_done(src);
            continue;
        }
        let mut before = Before::of(src, dest, acc);
        let moved = move_entry(src, dest, ctl, r, acc);
        before.met(acc);
        if acc.landed > before.landed || matches!(moved, Ok(Step::Done)) {
            arrived.push((src, before));
        }
        let step = match moved {
            Ok(step) => step,
            Err(e) => {
                ctl.on_line(Mark::Failed, acc.failed_at.as_deref().unwrap_or(src));
                let why = failed_why(&e, acc.failed_at.as_deref(), src);
                outcome = OpOutcome::Failed(why);
                break;
            }
        };
        if step == Step::Cancelled {
            outcome = OpOutcome::Cancelled;
            break;
        }
        ran.push((src, step, acc.unfinished.len() != named_before));
        ctl.on_item_done(src);
        went = (step == Step::Done).then_some(src.as_path());
        let pair_next =
            (order.get(at + 1)).is_some_and(|&n| crate::apple_double::is_beside(&sources[n], src));
        if !pair_next && acc.batch_is_full() {
            match settle_moves(ctl, r, acc) {
                Ok(true) => {}
                Ok(false) => {
                    outcome = OpOutcome::Cancelled;
                    break;
                }
                Err(e) => {
                    outcome = OpOutcome::Failed(e.to_string());
                    break;
                }
            }
        }
    }
    // what was copied before a cancel or a failure is moved all the same
    match settle_moves(ctl, r, acc) {
        Ok(true) => {}
        Ok(false) => outcome = OpOutcome::Cancelled,
        Err(e) => match outcome {
            OpOutcome::Failed(_) => acc.warnings.push(e.to_string()),
            _ => outcome = OpOutcome::Failed(e.to_string()),
        },
    }
    for (src, step, named) in ran {
        if acc.left.contains(src) {
            acc.partly(src, named);
            continue;
        }
        match step {
            Step::Done => {
                acc.copied += 1;
                acc.done_sources.push(src.clone());
            }
            Step::Partial | Step::SourceLeft => acc.partly(src, named),
            Step::Skipped | Step::Cancelled => {}
        }
    }
    // (now that the sources of a move to another disk are gone, or are not)
    let done: HashSet<&PathBuf> = acc.done_sources.iter().collect();
    let ended: Vec<_> = arrived
        .into_iter()
        .map(|(src, before)| (src, before, done.contains(src)))
        .collect();
    for (src, before, done) in ended {
        before.note(src, done, true, acc);
    }
    Ok(outcome)
}

/// `src` is the `._` file of `went`, whose rename took it to `dest` with it.
fn took_along(src: &Path, dest: &Path, went: Option<&Path>) -> bool {
    went.is_some_and(|w| crate::apple_double::is_beside(src, w)) && !exists(src) && exists(dest)
}

fn move_entry(
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    r: &Renamer,
    acc: &mut Acc,
) -> io::Result<Step> {
    let done = move_one(src, dest, ctl, r, acc);
    if done.is_err() && acc.failed_at.is_none() {
        acc.failed_at = Some(src.to_path_buf());
    }
    done
}

fn move_one(
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    r: &Renamer,
    acc: &mut Acc,
) -> io::Result<Step> {
    if ctl.is_cancelled() {
        return Ok(Step::Cancelled);
    }
    let mut replaced = false;
    let mut backup = None;
    let landed_before = acc.landed;
    if exists(dest) {
        match ctl.on_conflict(dest) {
            ConflictAction::Skip => {
                acc.skipped += 1;
                ctl.on_line(Mark::Skipped, src);
                return Ok(Step::Skipped);
            }
            ConflictAction::Cancel => return Ok(Step::Cancelled),
            ConflictAction::Overwrite => {}
        }
        let src_dir = is_real_dir(src);
        let dest_dir = is_real_dir(dest);
        if src_dir && dest_dir {
            // Merge: cannot rename over a directory. Move children one by one.
            acc.joined += 1;
            let stop = || ctl.is_cancelled();
            let Some(children) = list_names(None, src, &stop)? else {
                return Ok(Step::Cancelled);
            };
            let children = crate::apple_double::lead(children, &|x| {
                is_real_dir(&crate::platform::join_exact(src, x))
                    && is_real_dir(&crate::platform::join_exact(dest, x))
            });
            let children: Vec<PathBuf> = (children.iter())
                .map(|n| crate::platform::join_exact(src, n))
                .collect();
            let mut complete = true;
            // the child moved in whole a moment ago
            let mut went: Option<&Path> = None;
            for (i, cs) in children.iter().enumerate() {
                let cd = crate::platform::join_exact(dest, cs.file_name().unwrap_or_default());
                if took_along(cs, &cd, went) {
                    continue;
                }
                went = None;
                match move_entry(cs, &cd, ctl, r, acc)? {
                    Step::Cancelled => return Ok(Step::Cancelled),
                    Step::Done => went = Some(cs),
                    Step::Skipped | Step::Partial | Step::SourceLeft => complete = false,
                }
                let pair_next =
                    (children.get(i + 1)).is_some_and(|n| crate::apple_double::is_beside(n, cs));
                if !pair_next && acc.batch_is_full() && !settle_moves(ctl, r, acc)? {
                    return Ok(Step::Cancelled);
                }
            }
            if !settle_moves(ctl, r, acc)? {
                return Ok(Step::Cancelled);
            }
            // Leftovers (skipped entries) keep the source directory in place.
            if !complete || acc.top.as_ref().is_some_and(|t| acc.left.contains(t)) {
                return Ok(Step::Partial);
            }
            if crate::apple_double::partner(src).is_some() {
                acc.warnings.push(crate::tr!(
                    "{}: ._ 파일이 함께 지워지므로 원본 폴더를 남김",
                    "{}: source folder kept, its ._ file would go with it",
                    crate::platform::shown(src)
                ));
                return Ok(Step::Partial);
            }
            return Ok(match crate::platform::remove_empty_dir(src) {
                Ok(()) => {
                    acc.removed_dirs.push(src.to_path_buf());
                    Step::Done
                }
                Err(e) => {
                    acc.warnings.push(folder_kept(src, &e));
                    Step::Partial
                }
            });
        }
        if dest_dir {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "destination is a directory",
            ));
        }
        if src_dir {
            // rename(dir, file) is not allowed; the user confirmed replacing the
            // file. Park it and delete it only once the move succeeded.
            crate::apple_double::spare(dest)?;
            backup = Some(park_aside(dest)?);
        }
        // File onto file: rename replaces atomically, dest survives any failure.
        replaced = true;
    }
    // A parked destination is gone, so the plain no-clobber rename is the right one.
    let res = relocate(src, dest, ctl, r, acc, replaced && backup.is_none());
    let Some(b) = backup else {
        return res;
    };
    // the replaced file goes only when what replaces it is on the disk
    let res = match res {
        Ok(Step::Done) => match settle_moves(ctl, r, acc) {
            Ok(true) if acc.top.as_ref().is_some_and(|t| acc.left.contains(t)) => {
                Ok(Step::SourceLeft)
            }
            Ok(true) => Ok(Step::Done),
            Ok(false) => Ok(Step::Cancelled),
            Err(e) => Err(e),
        },
        other => other,
    };
    match res {
        Ok(Step::Done) => {
            let _ = fs::remove_file(&b);
            acc.overwritten += 1;
            Ok(Step::Done)
        }
        // The destination is complete (the replacement happened); only the source
        // cleanup failed. Drop the parked original, never the new data.
        Ok(Step::SourceLeft) => {
            let _ = fs::remove_file(&b);
            acc.overwritten += 1;
            Ok(Step::SourceLeft)
        }
        // Failure, cancel or an incomplete move: put the original file back.
        other => {
            restore_backup(&b, dest, acc)?;
            acc.landed = landed_before;
            match other {
                Ok(Step::Partial) => Ok(Step::Skipped),
                o => o,
            }
        }
    }
}

/// Rename `src` to `dest`, falling back to copy + remove across devices.
fn relocate(
    src: &Path,
    dest: &Path,
    ctl: &mut dyn OpControl,
    r: &Renamer,
    acc: &mut Acc,
    replaced: bool,
) -> io::Result<Step> {
    let rename_fn = if replaced { r.replace } else { r.noreplace };
    match rename_fn(src, dest) {
        Ok(()) => {}
        Err(e) if is_cross_device(&e) => {
            let (skipped_before, lossy_before) = (acc.skipped, acc.lossy);
            acc.manifest = Some(Vec::new());
            let step = copy_entry(src, dest, ctl, false, replaced, acc);
            let copied = acc.manifest.take().unwrap_or_default();
            match step? {
                Step::Cancelled => return Ok(Step::Cancelled),
                Step::Skipped | Step::Partial | Step::SourceLeft => return Ok(Step::Skipped),
                Step::Done => {
                    if acc.skipped != skipped_before {
                        // Something was not copied: the source is not fully moved,
                        // keep it intact.
                        return Ok(Step::Partial);
                    }
                    if acc.lossy != lossy_before {
                        // The copy lacks attributes the source has: keep both.
                        acc.warnings.push(crate::tr!(
                            "{}: 확장 속성·ACL을 다 옮기지 못해 원본을 지우지 않음",
                            "{}: source kept, not all extended attributes or ACLs could follow",
                            crate::platform::shown(src)
                        ));
                        return Ok(Step::Partial);
                    }
                    // copy_entry already counted the replaced file.
                    acc.pending.push(Pending {
                        src: src.to_path_buf(),
                        dest: dest.to_path_buf(),
                        top: acc.top.clone().unwrap_or_else(|| src.to_path_buf()),
                        copied,
                    });
                    return Ok(Step::Done);
                }
            }
        }
        Err(e) => return Err(e),
    }
    ctl.on_line(Mark::Done, src);
    if replaced {
        acc.overwritten += 1;
    }
    acc.moved(src, dest);
    Ok(Step::Done)
}

/// Move `src` to the exact path `dest`, refusing to overwrite anything.
/// Falls back to copy + remove across devices.
pub fn move_path_no_overwrite(src: &Path, dest: &Path) -> io::Result<()> {
    move_path_with(
        src,
        dest,
        &rename_noreplace,
        &rename_noreplace,
        &remove_entry,
    )
}

struct Quiet;
impl OpControl for Quiet {
    fn on_progress(&mut self, _: u64, _: &Path) {}
    fn is_cancelled(&self) -> bool {
        false
    }
    fn on_conflict(&mut self, _: &Path) -> ConflictAction {
        ConflictAction::Cancel
    }
}

fn move_path_with(
    src: &Path,
    dest: &Path,
    rename_fn: RenameFn,
    finalize_fn: RenameFn,
    remove_fn: &dyn Fn(&Path) -> io::Result<()>,
) -> io::Result<()> {
    if exists(dest) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "target already exists",
        ));
    }
    match rename_fn(src, dest) {
        Ok(()) => Ok(()),
        Err(e) if is_cross_device(&e) => {
            // Copy into a private temp sibling and finalize with a no-replace
            // rename, so a `dest` that appeared meanwhile is never touched.
            let tmp = temp_sibling(dest);
            let mut acc = Acc {
                manifest: Some(Vec::new()),
                ..Acc::default()
            };
            let res = copy_entry(src, &tmp, &mut Quiet, false, false, &mut acc);
            match res {
                // a copy without all its attributes or ACLs never replaces
                // the original either
                Ok(Step::Done) if acc.skipped == 0 && acc.lossy == 0 => {
                    let ready = flush(&mut Quiet, &mut acc).and_then(|_| finalize_fn(&tmp, dest));
                    if let Err(e) = ready {
                        // `tmp` is ours; `dest` (if any) belongs to someone else.
                        let _ = remove_source(&tmp);
                        return Err(e);
                    }
                    // the new name too, before the source goes
                    acc.unflushed.entry(dest);
                    flush(&mut Quiet, &mut acc)?;
                    let mut copied = acc.manifest.take().unwrap_or_default();
                    for c in &mut copied {
                        // under its final name now
                        c.dest = renamed(&c.dest, &tmp, dest);
                    }
                    let missed = missed_as(&acc.missed, &tmp, dest);
                    delete_copied(src, dest, &copied, &missed, remove_fn, &|_| false).map_err(
                        |left| {
                            // The copy at `dest` is complete; deleting it would risk the
                            // only full copy. Keep both.
                            io::Error::other(CleanupFailed(src.to_path_buf(), left.said()))
                        },
                    )
                }
                other => {
                    let _ = remove_source(&tmp);
                    match other {
                        Err(e) => Err(e),
                        _ if acc.lossy > 0 => Err(io::Error::other(
                            "extended attributes or ACLs could not follow",
                        )),
                        _ => Err(io::Error::other("could not copy every entry")),
                    }
                }
            }
        }
        Err(e) => Err(e),
    }
}

/// `missed`, noted under `tmp`, as named under `dest`.
fn missed_as(missed: &HashSet<PathBuf>, tmp: &Path, dest: &Path) -> HashSet<PathBuf> {
    missed.iter().map(|p| renamed(p, tmp, dest)).collect()
}

/// The data was restored/copied to the new place but the old place could not be
/// fully removed; both copies are kept.
#[derive(Debug)]
pub struct CleanupFailed(pub PathBuf, pub String);

impl std::fmt::Display for CleanupFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self(path, left) = self;
        write!(
            f,
            "copied, but could not clean up {} ({left})",
            path.display()
        )
    }
}

impl std::error::Error for CleanupFailed {}

/// Rename that never replaces an existing `to` (atomic where the OS supports it).
pub(crate) fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    crate::apple_double::spare_new(to)?;
    #[cfg(target_os = "macos")]
    let reserve: Option<RenameFn> = Some(&reserve_and_rename);
    #[cfg(not(target_os = "macos"))]
    let reserve = None;
    let link = |a: &Path, b: &Path| fs::hard_link(a, b);
    rename_noreplace_with(from, to, &rename_noreplace_os, &link, reserve)
}

/// [`rename_noreplace`] for a rename that may only spell the name anew (letter
/// case, Unicode composition) on a drive that ignores the difference, whatever
/// the system (exFAT on Linux): the new name then "exists", as the file itself,
/// and it goes through a temporary name.
pub(crate) fn rename_noreplace_or_recase(from: &Path, to: &Path) -> io::Result<()> {
    recase_with(from, to, &rename_noreplace, &same_file, &listed, &|| {
        case_only_two_step(from, to, &mut || temp_sibling(from)).map(|_| ())
    })
}

/// The same where `to` is there already: `None` when that is another file.
pub(crate) fn recase(from: &Path, to: &Path) -> Option<io::Result<()>> {
    match is_recase(from, to, &same_file, &listed) {
        Ok(true) => Some(rename_noreplace_or_recase(from, to)),
        Ok(false) => None,
        Err(e) => Some(Err(e)),
    }
}

/// Whether `to` is another spelling of the entry `from`; an error when the
/// folder cannot be read to tell. Which names a drive takes for one is its own
/// affair, so they need not fold alike here. [`same_file`] compares file IDs on
/// unix and resolved paths on Windows: on unix it does not tell another hard
/// link apart, which is left to [`listed`]. A change of trailing dots or spaces
/// is not a spelling either: Win32 reads `a.` as `a`, so the rename could leave
/// the name as it was and report success. Whatever slips through still never
/// replaces anything: the last defence is the no-replace rename.
///
/// On HFS+, which stores NFD, an NFC rename succeeds with the stored name
/// unchanged.
fn is_recase(
    from: &Path,
    to: &Path,
    same: &dyn Fn(&Path, &Path) -> bool,
    listed: &dyn Fn(&Path, &Path) -> io::Result<bool>,
) -> io::Result<bool> {
    let tail = |p: &Path| {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        name[name.trim_end_matches(['.', ' ']).len()..].to_string()
    };
    if from == to || tail(from) != tail(to) || !same(from, to) {
        return Ok(false);
    }
    match listed(from, to) {
        Ok(taken) => Ok(!taken),
        Err(e) => Err(io::Error::new(
            e.kind(),
            crate::tr!(
                "폴더를 읽을 수 없어 이름을 바꿀 수 없음: {e}",
                "Cannot rename, the folder could not be read: {e}"
            ),
        )),
    }
}

/// Whether the folder of `to` shows it to be an entry of its own: one has
/// exactly that name, byte for byte, or, where the names of `from` and `to`
/// differ by more than case and composition, another one is a hard link of
/// `from`. A plain change of case goes on with links beside it.
fn listed(from: &Path, to: &Path) -> io::Result<bool> {
    let (Some(dir), Some(name)) = (to.parent(), to.file_name()) else {
        return Ok(true);
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let folded = |p: &Path| {
        let name = p.file_name().and_then(|n| n.to_str());
        name.map(|n| crate::rename::key(n, true))
    };
    let respelled = folded(from).is_some() && folded(from) == folded(to);
    let inode = if respelled {
        None
    } else {
        inode_in(from, dir)?
    };
    // the entry of `from` itself, under whatever spelling the drive stores
    let own = usize::from(from.parent() == to.parent());
    let mut links = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == name {
            return Ok(true);
        }
        if inode.is_some() && entry_inode(&entry) == inode {
            links += 1;
        }
    }
    Ok(links > own)
}

/// The inode to look for in the listing of `dir`: that of `from`, when both are
/// on one device.
#[cfg(unix)]
fn inode_in(from: &Path, dir: &Path) -> io::Result<Option<u64>> {
    use std::os::unix::fs::MetadataExt;
    let (from, dir) = (fs::symlink_metadata(from)?, fs::metadata(dir)?);
    Ok((from.dev() == dir.dev()).then(|| from.ino()))
}

#[cfg(unix)]
fn entry_inode(entry: &fs::DirEntry) -> Option<u64> {
    use std::os::unix::fs::DirEntryExt;
    Some(entry.ino())
}

/// Not available on Windows: a listing gives no file ID there. [`same_file`]
/// compares paths, so another hard link does not get this far anyway.
#[cfg(windows)]
fn inode_in(_from: &Path, _dir: &Path) -> io::Result<Option<u64>> {
    Ok(None)
}

#[cfg(windows)]
fn entry_inode(_entry: &fs::DirEntry) -> Option<u64> {
    None
}

fn recase_with(
    from: &Path,
    to: &Path,
    rename: RenameFn,
    same: &dyn Fn(&Path, &Path) -> bool,
    listed: &dyn Fn(&Path, &Path) -> io::Result<bool>,
    two_step: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    match rename(from, to) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if is_recase(from, to, same, listed)? {
                two_step()
            } else {
                Err(e)
            }
        }
        done => done,
    }
}

/// [`rename_noreplace`] with injectable primitives: `os` is the atomic no-replace
/// rename, `link` the hard-link used when `os` is unsupported, `reserve` what is
/// left where there are no links either ([`reserve_and_rename`]).
///
/// Without the atomic rename a check-then-rename would race, so regular files go
/// through link + unlink (link fails atomically if the target exists) and
/// anything else is refused, unless there is `reserve`.
fn rename_noreplace_with(
    from: &Path,
    to: &Path,
    os: RenameFn,
    link: RenameFn,
    reserve: Option<RenameFn>,
) -> io::Result<()> {
    let last = || reserve.map_or_else(|| Err(unsafe_rename()), |reserve| reserve(from, to));
    match os(from, to) {
        Err(e) if is_unsupported(&e) => {
            if !fs::symlink_metadata(from)?.is_file() {
                return last();
            }
            match link(from, to) {
                Ok(()) => {
                    if let Err(e) = fs::remove_file(from) {
                        let _ = fs::remove_file(to);
                        return Err(e);
                    }
                    Ok(())
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
                Err(e) if is_cross_device(&e) || is_unsupported(&e) || is_link_refused(&e) => {
                    last()
                }
                Err(e) => Err(e),
            }
        }
        other => other,
    }
}

/// Move `from` to `to` where the system has neither a rename that refuses a
/// taken name nor hard links (macOS on exFAT, HDIR-385). The name is taken
/// first, by making an empty file or folder there, which does refuse a taken
/// one; then `from` is renamed over that. A folder goes only over an empty
/// one, whoever made it. For a file, what is there is looked at once more: only
/// a write between that look and the rename could be lost. A crash between the
/// two steps leaves the empty entry, and `from` as it was.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn reserve_and_rename(from: &Path, to: &Path) -> io::Result<()> {
    reserve_and_rename_with(from, to, &|| {})
}

/// `meanwhile` runs between the two steps.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn reserve_and_rename_with(from: &Path, to: &Path, meanwhile: &dyn Fn()) -> io::Result<()> {
    let taken = || io::Error::from(io::ErrorKind::AlreadyExists);
    // (the create refuses it too, where the drive honours that)
    if exists(to) {
        return Err(taken());
    }
    crate::apple_double::spare(to)?;
    let kind = fs::symlink_metadata(from)?.file_type();
    let made = if kind.is_dir() {
        fs::create_dir(to)?;
        fs::symlink_metadata(to)?
    } else if kind.is_file() {
        let new = fs::OpenOptions::new().write(true).create_new(true).open(to);
        new?.metadata()?
    } else {
        return Err(unsafe_rename());
    };
    meanwhile();
    let ours = || {
        fs::symlink_metadata(to).is_ok_and(|m| {
            file_id(&m) == file_id(&made)
                && m.file_type() == made.file_type()
                && (m.is_dir() || m.len() == 0)
        })
    };
    if !ours() {
        return Err(taken());
    }
    fs::rename(from, to).map_err(|e| {
        if e.kind() == io::ErrorKind::DirectoryNotEmpty {
            return taken();
        }
        if ours() {
            let _ = remove_entry(to);
        }
        e
    })
}

fn unsafe_rename() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        crate::i18n::t(
            "이 파일시스템은 안전한 이름 변경을 지원하지 않음",
            "This filesystem has no rename that never replaces a file",
        ),
    )
}

pub fn make_dir(parent: &Path, name: &str) -> io::Result<PathBuf> {
    validate_name(name)?;
    let p = parent.join(name);
    crate::apple_double::spare_new(&p)?;
    fs::create_dir(&p)?;
    Ok(p)
}

/// An empty file `parent/name`; an existing name (a dangling link too) is an
/// error, never replaced.
pub fn make_file(parent: &Path, name: &str) -> io::Result<PathBuf> {
    validate_name(name)?;
    let p = parent.join(name);
    crate::apple_double::spare_new(&p)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&p)?;
    Ok(p)
}

/// `path` -> temp -> `target`, for a rename to another spelling of the name.
/// The temp step never replaces anything: a taken temp name is skipped for a
/// fresh one.
fn case_only_two_step(
    path: &Path,
    target: &Path,
    next: &mut dyn FnMut() -> PathBuf,
) -> io::Result<()> {
    let tmp = park_aside_with(path, next)?;
    if let Err(e) = rename_noreplace(&tmp, target) {
        return Err(match rename_noreplace(&tmp, path) {
            Ok(()) => e,
            // it has neither name: say where it is
            Err(_) => io::Error::new(
                e.kind(),
                crate::tr!(
                    "{e} · 지금 이름: {}",
                    "{e} · its name now: {}",
                    crate::platform::shown(&tmp)
                ),
            ),
        });
    }
    Ok(())
}

pub fn rename(path: &Path, new_name: &str) -> io::Result<PathBuf> {
    validate_name(new_name)?;
    let target = path.with_file_name(new_name);
    if exists(&target) {
        // Another case or composition on a drive that ignores it: target IS
        // the source. So it is, plainly, under the name it has.
        if target == path || is_recase(path, &target, &same_file, &listed)? {
            case_only_two_step(path, &target, &mut || temp_sibling(path))?;
            return Ok(target);
        }
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "target already exists",
        ));
    }
    rename_noreplace(path, &target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::platform::open_source;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::time::{Duration, SystemTime};
    use tempfile::tempdir;

    #[test]
    fn a_change_of_case_goes_in_two_steps_only_for_the_same_file() {
        let taken: RenameFn = &|_, _| Err(io::Error::from(io::ErrorKind::AlreadyExists));
        let denied: RenameFn = &|_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let run = |rename: RenameFn, to: &str, same: bool, listed: bool| {
            let steps = std::cell::Cell::new(0);
            let two = || {
                steps.set(steps.get() + 1);
                Ok(())
            };
            let r = recase_with(
                Path::new("d/a é"),
                Path::new(to),
                rename,
                &|_, _| same,
                &|_, _| Ok(listed),
                &two,
            );
            (r.is_ok(), steps.get())
        };
        assert_eq!(run(taken, "d/A É", true, false), (true, 1));
        let decomposed = "d/a e\u{301}";
        assert_eq!(
            run(taken, decomposed, true, false),
            (true, 1),
            "composition"
        );
        assert_eq!(
            run(taken, "d/A É", false, false),
            (false, 0),
            "another file"
        );
        assert_eq!(run(taken, "d/b", true, true), (false, 0), "a hard link");
        for win32 in ["d/a é.", "d/a é "] {
            assert_eq!(run(taken, win32, true, false), (false, 0), "{win32:?}");
        }
        assert_eq!(run(denied, "d/A É", true, false), (false, 0));
        assert_eq!(run(&|_, _| Ok(()), "d/A É", true, false), (true, 0));
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_not_an_existing_target() {
        let e = recase_with(
            Path::new("d/a"),
            Path::new("d/A"),
            &|_, _| Err(io::Error::from(io::ErrorKind::AlreadyExists)),
            &|_, _| true,
            &|_, _| Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            &|| panic!("nothing may move"),
        )
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn rename_in_an_unreadable_folder_says_so() {
        let t = tempdir().unwrap();
        let dir = t.path().join("d");
        fs::create_dir(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("A"));
        fs::write(&a, "x").unwrap();
        // `A` is `a` where the drive folds case; elsewhere it is made a link
        let _ = fs::hard_link(&a, &b);
        let mode = |m| fs::set_permissions(&dir, fs::Permissions::from_mode(m)).unwrap();
        mode(0o300);
        if fs::read_dir(&dir).is_ok() {
            mode(0o700);
            eprintln!("SKIPPED: the folder is readable all the same (root)");
            return;
        }
        let (renamed, undone) = (rename(&a, "A"), recase(&a, &b));
        mode(0o700);
        let undone = undone.expect("an answer, not another file");
        for e in [renamed.unwrap_err(), undone.unwrap_err()] {
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied, "{e}");
        }
        assert_eq!(fs::read_to_string(&a).unwrap(), "x");
    }

    /// Old and new spellings of one name, as a drive may or may not fold them.
    const SPELLINGS: [(&str, &str); 4] = [
        ("\u{1100}\u{1161} '1'.txt", "\u{ac00} '1'.txt"),
        ("\u{ac00} '1'.txt", "\u{1100}\u{1161} '1'.txt"),
        ("e\u{301}", "\u{e9}"),
        ("e\u{301} a", "\u{c9} A"),
    ];

    #[test]
    fn rename_to_another_composition() {
        for (old, new) in SPELLINGS {
            let t = tempdir().unwrap();
            let a = t.path().join(old);
            fs::write(&a, "x").unwrap();
            let to = rename(&a, new).unwrap();
            assert_eq!(names(t.path()), vec![new], "{old:?} -> {new:?}");
            assert_eq!(fs::read_to_string(to).unwrap(), "x");
        }
    }

    #[test]
    fn rename_to_another_composition_never_replaces_another_file() {
        for (old, new) in SPELLINGS {
            let t = tempdir().unwrap();
            let (a, b) = (t.path().join(old), t.path().join(new));
            fs::write(&a, "x").unwrap();
            if make_file(t.path(), new).is_err() {
                continue; // one name on this drive
            }
            let e = rename(&a, new).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_to_string(&a).unwrap(), "x");
            assert_eq!(fs::read_to_string(&b).unwrap(), "");
        }
    }

    #[test]
    fn a_change_of_composition_is_taken_back() {
        for (old, new) in SPELLINGS {
            let t = tempdir().unwrap();
            let a = t.path().join(old);
            fs::write(&a, "x").unwrap();
            let to = rename(&a, new).unwrap();
            // as undo does it
            if exists(&a) {
                recase(&to, &a).expect("the same entry").unwrap();
            } else {
                rename_noreplace(&to, &a).unwrap();
            }
            assert_eq!(names(t.path()), vec![old], "{new:?} -> {old:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn another_hard_link_is_not_another_spelling() {
        let pairs = [("foo", "bar"), ("foo", "Foo")];
        for (old, new) in pairs.into_iter().chain(SPELLINGS) {
            let t = tempdir().unwrap();
            let (a, b) = (t.path().join(old), t.path().join(new));
            fs::write(&a, "x").unwrap();
            if fs::hard_link(&a, &b).is_err() {
                continue; // one name on this drive
            }
            assert!(recase(&a, &b).is_none(), "{old:?} -> {new:?}");
            let e = rename(&a, new).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(names(t.path()).len(), 2);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_counts_only_where_the_names_do_not_fold_alike() {
        let t = tempdir().unwrap();
        let a = t.path().join("abc");
        fs::write(&a, "x").unwrap();
        let taken = |to: &str| listed(&a, &t.path().join(to)).unwrap();
        assert!(!taken("xyz"), "no link");
        fs::hard_link(&a, t.path().join("XYZ")).unwrap();
        assert!(taken("xyz"), "the link, typed in another case");
        assert!(!taken("ABC"), "a change of case with a link beside");
    }

    /// The link is listed under another spelling than the one typed.
    #[cfg(unix)]
    #[test]
    fn a_hard_link_typed_in_another_case_is_refused_before_any_move() {
        let t = tempdir().unwrap();
        let a = t.path().join("abc");
        fs::write(&a, "x").unwrap();
        fs::hard_link(&a, t.path().join("XYZ")).unwrap();
        let xyz = t.path().join("xyz");
        if !exists(&xyz) {
            eprintln!("SKIPPED the refusal: this drive does not fold case");
            rename(&a, "xyz").unwrap();
            assert_eq!(names(t.path()), vec!["XYZ", "xyz"]);
            return;
        }
        assert!(recase(&a, &xyz).is_none(), "not even tried");
        let e = rename(&a, "xyz").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(names(t.path()), vec!["XYZ", "abc"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_change_of_case_goes_through_with_a_link_beside() {
        use std::os::unix::fs::MetadataExt;
        let t = tempdir().unwrap();
        let (a, def) = (t.path().join("abc"), t.path().join("def"));
        fs::write(&a, "x").unwrap();
        fs::hard_link(&a, &def).unwrap();
        if !exists(&t.path().join("ABC")) {
            eprintln!("SKIPPED: this drive does not fold case");
            return;
        }
        let inode = fs::metadata(&def).unwrap().ino();
        rename(&a, "ABC").unwrap();
        assert_eq!(names(t.path()), vec!["ABC", "def"]);
        assert_eq!(fs::metadata(&def).unwrap().ino(), inode);
        assert_eq!(fs::read_to_string(&def).unwrap(), "x");
    }

    #[cfg(windows)]
    #[test]
    fn rename_to_its_own_8_3_name_gives_the_name_typed() {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let t = tempdir().unwrap();
        let long = "longfilename_test.txt";
        let a = t.path().join(long);
        fs::write(&a, "x").unwrap();
        fs::write(t.path().join("other.txt"), "y").unwrap();
        let w: Vec<u16> = a.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut buf = vec![0u16; 1024];
        let n = unsafe { GetShortPathNameW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        assert!(n > 0 && (n as usize) < buf.len(), "GetShortPathNameW: {n}");
        let short = PathBuf::from(OsString::from_wide(&buf[..n as usize]));
        // the folders may be shortened too: only the file's own name matters
        let short = short.file_name().unwrap().to_str().unwrap().to_string();
        if short.eq_ignore_ascii_case(long) {
            eprintln!("SKIPPED: no 8.3 names on this volume");
            return;
        }
        let to = rename(&a, &short).unwrap();
        let mut left = vec![short.clone(), "other.txt".to_string()];
        left.sort();
        assert_eq!(names(t.path()), left);
        assert_eq!(fs::read_to_string(to).unwrap(), "x");
        assert_eq!(fs::read_to_string(t.path().join("other.txt")).unwrap(), "y");
    }

    #[test]
    fn a_file_that_appears_between_the_two_steps_is_not_replaced() {
        let t = tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::write(&a, "x").unwrap();
        let e = case_only_two_step(&a, &b, &mut || {
            make_file(t.path(), "b").unwrap();
            t.path().join(".tmp")
        })
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(names(t.path()), vec!["a", "b"]);
        assert_eq!(fs::read_to_string(&a).unwrap(), "x");
        assert_eq!(fs::read_to_string(&b).unwrap(), "");
    }

    #[test]
    fn rename_to_its_own_name_changes_nothing() {
        let t = tempdir().unwrap();
        let a = t.path().join("foo");
        fs::write(&a, "x").unwrap();
        assert_eq!(rename(&a, "foo").unwrap(), a);
        assert_eq!(names(t.path()), vec!["foo"]);
    }

    #[test]
    fn a_change_of_case_never_replaces_a_file() {
        let t = tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("A"));
        fs::write(&a, "a").unwrap();
        // one file on a drive that ignores case, two hard links on others
        let two = fs::hard_link(&a, &b).is_ok();
        assert_eq!(rename_noreplace_or_recase(&a, &b).is_ok(), !two);
        assert_eq!(
            fs::read_dir(t.path()).unwrap().count(),
            1 + usize::from(two)
        );
        assert_eq!(fs::read_to_string(&b).unwrap(), "a");
    }

    struct Ctl {
        progress: u64,
        done: Vec<PathBuf>,
        conflicts: Vec<PathBuf>,
        action: ConflictAction,
        cancel_on_progress: bool,
        cancelled: bool,
    }
    impl Ctl {
        fn new(action: ConflictAction) -> Self {
            Ctl {
                progress: 0,
                done: vec![],
                conflicts: vec![],
                action,
                cancel_on_progress: false,
                cancelled: false,
            }
        }
    }
    impl OpControl for Ctl {
        fn on_progress(&mut self, d: u64, _c: &Path) {
            self.progress += d;
            if self.cancel_on_progress {
                self.cancelled = true;
            }
        }
        fn on_file_done(&mut self, p: &Path) {
            self.done.push(p.to_path_buf());
        }
        fn is_cancelled(&self) -> bool {
            self.cancelled
        }
        fn on_conflict(&mut self, d: &Path) -> ConflictAction {
            self.conflicts.push(d.to_path_buf());
            self.action
        }
    }

    fn failed(r: OpReport) -> String {
        match r.outcome {
            OpOutcome::Failed(m) => m,
            o => panic!("expected Failed, got {o:?}"),
        }
    }

    fn ctl() -> Ctl {
        Ctl::new(ConflictAction::Cancel)
    }

    #[test]
    fn listing_a_big_folder_stops_when_esc_is_pressed() {
        use std::cell::Cell;
        let t = tempfile::tempdir().unwrap();
        for i in 0..1000 {
            fs::write(t.path().join(format!("f{i:04}")), "").unwrap();
        }
        let polls = Cell::new(0usize);
        let never = || {
            polls.set(polls.get() + 1);
            false
        };
        let all = list_names(None, t.path(), &never)
            .unwrap()
            .expect("not cancelled");
        assert_eq!(all.len(), 1000);
        assert!(
            polls.get() >= 1000 / LIST_POLL,
            "polled while listing: {}",
            polls.get()
        );
        // Esc after the first poll: the listing gives up
        let calls = Cell::new(0usize);
        let soon = || {
            calls.set(calls.get() + 1);
            calls.get() > 1
        };
        assert_eq!(list_names(None, t.path(), &soon).unwrap(), None);
        #[cfg(unix)]
        {
            let d = crate::platform::open_src_dir(None, t.path())
                .unwrap()
                .unwrap();
            assert_eq!(
                list_names(Some(&d), t.path(), &never)
                    .unwrap()
                    .unwrap()
                    .len(),
                1000
            );
            calls.set(0);
            assert_eq!(list_names(Some(&d), t.path(), &soon).unwrap(), None);
        }
    }

    #[test]
    fn copy_file() {
        let t = tempdir().unwrap();
        let (src, dst) = (t.path().join("a.txt"), t.path().join("dst"));
        fs::write(&src, "hello").unwrap();
        fs::create_dir(&dst).unwrap();
        let mut c = ctl();
        assert_eq!(
            copy_items(std::slice::from_ref(&src), &dst, &mut c).outcome,
            OpOutcome::Done
        );
        assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
        assert!(src.exists());
        assert_eq!(c.progress, 5);
        assert_eq!(c.done, vec![dst.join("a.txt")]);
    }

    /// A user-settable extended attribute name on this OS (Finder tags on
    /// macOS are `com.apple.metadata:_kMDItemUserTags`).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    const XATTR: &str = if cfg!(target_os = "macos") {
        "com.apple.metadata:_kMDItemUserTags"
    } else {
        "user.hdir.test"
    };

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn copy_keeps_extended_attributes_of_files_and_folders() {
        let t = tempdir().unwrap();
        let src = t.path().join("src");
        let dst = t.path().join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("sub/tagged.txt"), "x").unwrap();
        // read-only, so the attribute must be set before the mode
        fs::set_permissions(
            src.join("sub/tagged.txt"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        let tag = b"bplist00\xa1\x01UGreen\n2";
        let set = |p: &Path, v: &[u8]| crate::platform::xattr_set_path(p, XATTR, v);
        if let Err(e) = set(&src.join("sub"), tag) {
            // only a filesystem without xattrs may skip the test
            let unsupported =
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP);
            assert!(unsupported, "{e}");
            eprintln!("skipped: no xattr support here ({e})");
            return;
        }
        fs::set_permissions(
            src.join("sub/tagged.txt"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        set(&src.join("sub/tagged.txt"), tag).unwrap();
        fs::set_permissions(
            src.join("sub/tagged.txt"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        let mut c = ctl();
        let r = copy_items(std::slice::from_ref(&src), &dst, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let get = |p: &Path| crate::platform::xattr_get_path(p, XATTR).unwrap();
        assert_eq!(
            get(&dst.join("src/sub/tagged.txt")).as_deref(),
            Some(&tag[..])
        );
        assert_eq!(
            get(&dst.join("src/sub")).as_deref(),
            Some(&tag[..]),
            "folders too"
        );
        let m = fs::metadata(dst.join("src/sub/tagged.txt")).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o444);
    }

    #[cfg(unix)]
    #[test]
    fn copy_nested_dir_preserves_content_perms_mtime() {
        let t = tempdir().unwrap();
        let src = t.path().join("src");
        let dst = t.path().join("dst");
        fs::create_dir_all(src.join("sub/deep")).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("sub/deep/f.bin"), [1u8, 2, 3]).unwrap();
        fs::write(src.join("top.sh"), "x").unwrap();
        fs::set_permissions(src.join("top.sh"), fs::Permissions::from_mode(0o750)).unwrap();
        let mt = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        fs::File::options()
            .write(true)
            .open(src.join("top.sh"))
            .unwrap()
            .set_modified(mt)
            .unwrap();
        let mut c = ctl();
        copy_items(&[src], &dst, &mut c);
        assert_eq!(fs::read(dst.join("src/sub/deep/f.bin")).unwrap(), [1, 2, 3]);
        let m = fs::metadata(dst.join("src/top.sh")).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o750);
        assert_eq!(m.modified().unwrap(), mt);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_preserved() {
        let t = tempdir().unwrap();
        let dst = t.path().join("dst");
        fs::create_dir(&dst).unwrap();
        fs::write(t.path().join("target"), "t").unwrap();
        let link = t.path().join("lnk");
        std::os::unix::fs::symlink("target", &link).unwrap();
        copy_items(&[link], &dst, &mut ctl());
        let m = fs::symlink_metadata(dst.join("lnk")).unwrap();
        assert!(m.file_type().is_symlink());
        assert_eq!(
            fs::read_link(dst.join("lnk")).unwrap(),
            PathBuf::from("target")
        );
    }

    fn conflict_setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempdir().unwrap();
        let src = t.path().join("f.txt");
        let dst = t.path().join("dst");
        fs::create_dir(&dst).unwrap();
        fs::write(&src, "new").unwrap();
        fs::write(dst.join("f.txt"), "old").unwrap();
        (t, src, dst)
    }

    #[test]
    fn conflict_overwrite() {
        let (_t, src, dst) = conflict_setup();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        assert_eq!(copy_items(&[src], &dst, &mut c).outcome, OpOutcome::Done);
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "new");
        assert_eq!(c.conflicts, vec![dst.join("f.txt")]);
    }

    #[test]
    fn conflict_skip() {
        let (_t, src, dst) = conflict_setup();
        let mut c = Ctl::new(ConflictAction::Skip);
        assert_eq!(copy_items(&[src], &dst, &mut c).outcome, OpOutcome::Done);
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "old");
    }

    #[test]
    fn conflict_cancel() {
        let (_t, src, dst) = conflict_setup();
        let mut c = Ctl::new(ConflictAction::Cancel);
        assert_eq!(
            copy_items(&[src], &dst, &mut c).outcome,
            OpOutcome::Cancelled
        );
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "old");
    }

    #[test]
    fn overwrite_merges_dirs() {
        let t = tempdir().unwrap();
        let src = t.path().join("d");
        let dst = t.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(dst.join("d")).unwrap();
        fs::write(src.join("a"), "new-a").unwrap();
        fs::write(src.join("b"), "new-b").unwrap();
        fs::write(dst.join("d/a"), "old-a").unwrap();
        fs::write(dst.join("d/keep"), "keep").unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        copy_items(&[src], &dst, &mut c);
        assert_eq!(fs::read_to_string(dst.join("d/a")).unwrap(), "new-a");
        assert_eq!(fs::read_to_string(dst.join("d/b")).unwrap(), "new-b");
        assert_eq!(fs::read_to_string(dst.join("d/keep")).unwrap(), "keep");
        assert_eq!(c.conflicts.len(), 2); // dir itself + file a
    }

    #[test]
    fn copy_into_self_rejected() {
        let t = tempdir().unwrap();
        let src = t.path().join("d");
        fs::create_dir_all(src.join("sub")).unwrap();
        for dest in [src.clone(), src.join("sub")] {
            let e = failed(copy_items(std::slice::from_ref(&src), &dest, &mut ctl()));
            assert!(e.contains("same") || e.contains("itself"), "{e}");
            let e = failed(move_items(std::slice::from_ref(&src), &dest, &mut ctl()));
            assert!(e.contains("same") || e.contains("itself"), "{e}");
        }
    }

    #[test]
    fn same_path_rejected() {
        let t = tempdir().unwrap();
        let f = t.path().join("f");
        fs::write(&f, "x").unwrap();
        let e = failed(copy_items(std::slice::from_ref(&f), t.path(), &mut ctl()));
        assert!(e.contains("same") || e.contains("itself"), "{e}");
        let e = failed(move_items(std::slice::from_ref(&f), t.path(), &mut ctl()));
        assert!(e.contains("same") || e.contains("itself"), "{e}");
        assert_eq!(fs::read_to_string(&f).unwrap(), "x");
    }

    #[test]
    fn cancel_mid_copy_removes_partial() {
        let t = tempdir().unwrap();
        let src = t.path().join("big");
        let dst = t.path().join("dst");
        fs::create_dir(&dst).unwrap();
        fs::write(&src, vec![7u8; 3 * 1024 * 1024]).unwrap();
        let mut c = ctl();
        c.cancel_on_progress = true;
        assert_eq!(
            copy_items(&[src], &dst, &mut c).outcome,
            OpOutcome::Cancelled
        );
        assert!(!dst.join("big").exists());
        assert!(c.progress < 3 * 1024 * 1024);
    }

    #[cfg(unix)]
    #[test]
    fn progress_sum_equals_measure() {
        let t = tempdir().unwrap();
        let src = t.path().join("s");
        let dst = t.path().join("dst");
        fs::create_dir_all(src.join("n")).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("a"), vec![1u8; 2_500_000]).unwrap();
        fs::write(src.join("n/b"), "bb").unwrap();
        fs::write(src.join("empty"), "").unwrap();
        std::os::unix::fs::symlink("a", src.join("l")).unwrap();
        let tot = measure(std::slice::from_ref(&src)).unwrap();
        assert_eq!(
            tot,
            Totals {
                files: 4,
                bytes: 2_500_002
            }
        );
        let mut c = ctl();
        copy_items(&[src], &dst, &mut c);
        assert_eq!(c.progress, tot.bytes);
    }

    #[test]
    fn move_same_fs() {
        let t = tempdir().unwrap();
        let src = t.path().join("d");
        let dst = t.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("f"), "x").unwrap();
        assert_eq!(
            move_items(std::slice::from_ref(&src), &dst, &mut ctl()).outcome,
            OpOutcome::Done
        );
        assert!(!src.exists());
        assert_eq!(fs::read_to_string(dst.join("d/f")).unwrap(), "x");
    }

    #[test]
    fn move_conflict_skip_keeps_source() {
        let (_t, src, dst) = conflict_setup();
        let mut c = Ctl::new(ConflictAction::Skip);
        move_items(std::slice::from_ref(&src), &dst, &mut c);
        assert!(src.exists());
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "old");
    }

    #[test]
    fn move_conflict_overwrite_replaces() {
        let (_t, src, dst) = conflict_setup();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        move_items(std::slice::from_ref(&src), &dst, &mut c);
        assert!(!src.exists());
        assert_eq!(fs::read_to_string(dst.join("f.txt")).unwrap(), "new");
    }

    #[test]
    fn move_fallback_on_exdev() {
        let t = tempdir().unwrap();
        let src = t.path().join("d");
        let dst = t.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("f"), "x").unwrap();
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        let mut c = ctl();
        let r = move_items_with(std::slice::from_ref(&src), &dst, &mut c, &exdev);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(!src.exists());
        assert_eq!(fs::read_to_string(dst.join("d/f")).unwrap(), "x");
        assert_eq!(c.progress, 1);
    }

    /// An xattr the target disk cannot hold (FAT): a copy warns, a move
    /// across disks keeps the source.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn xattrs_lost_on_the_way_keep_a_moved_source() {
        let t = tempdir().unwrap();
        let src = t.path().join("d");
        let dst = t.path().join("dst");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("f"), "x").unwrap();
        let attr = if cfg!(target_os = "macos") {
            "com.apple.ResourceFork"
        } else {
            "user.hdir"
        };
        if let Err(e) = crate::platform::xattr_set_path(&src.join("f"), attr, b"1") {
            assert!(
                matches!(e.raw_os_error(), Some(c) if c == libc::ENOTSUP || c == libc::EOPNOTSUPP),
                "{e}"
            );
            return;
        }
        let r = crate::platform::refuse_xattr_writes(|| {
            copy_items(std::slice::from_ref(&src), &dst, &mut ctl())
        });
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(
            r.warnings.iter().any(|w| w.contains(attr)),
            "{:?}",
            r.warnings
        );
        fs::remove_dir_all(dst.join("d")).unwrap();
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        let r = crate::platform::refuse_xattr_writes(|| {
            move_items_with(std::slice::from_ref(&src), &dst, &mut ctl(), &exdev)
        });
        assert!(src.join("f").exists(), "source kept");
        assert_eq!(r.partial, 1, "{r:?}");
        assert!(
            r.warnings.iter().any(|w| w.contains(attr)),
            "{:?}",
            r.warnings
        );
    }

    /// macOS: an ACL that cannot follow (a deny rule for `nobody`) leaves the copy
    /// private to its owner rather than open by its mode bits.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_copy_whose_acl_cannot_follow_is_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempdir().unwrap();
        let src = t.path().join("s");
        let dst = t.path().join("dst");
        fs::create_dir_all(src.join("d")).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("d/f"), "x").unwrap();
        fs::set_permissions(src.join("d/f"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(src.join("d"), fs::Permissions::from_mode(0o755)).unwrap();
        for p in [src.join("d/f"), src.join("d")] {
            let st = std::process::Command::new("chmod")
                .args(["+a", "nobody deny read"])
                .arg(&p)
                .status()
                .unwrap();
            assert!(st.success());
        }
        let r =
            crate::platform::refuse_xattr_writes(|| copy_items(&[src.join("d")], &dst, &mut ctl()));
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dst.join("d/f")), 0o600, "{:?}", r.warnings);
        assert_eq!(mode(&dst.join("d")), 0o700);
        assert!(
            r.warnings.iter().any(|w| w.contains("ACL")),
            "{:?}",
            r.warnings
        );
        // and with a target that takes it, the ACL itself travels
        let r = copy_items(
            &[src.join("d")],
            &{
                let d2 = t.path().join("dst2");
                fs::create_dir(&d2).unwrap();
                d2
            },
            &mut ctl(),
        );
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(mode(&t.path().join("dst2/d/f")), 0o644);
        // the same ACL entries as the source, on the file and the folder;
        // `-n` prints the UUID of `nobody`, as the name lookup can fail under load
        let entries = |p: &Path| -> Vec<String> {
            let out = std::process::Command::new("ls")
                .arg("-lend")
                .arg(p)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .skip(1)
                .map(|l| l.trim().to_string())
                .collect()
        };
        for rel in ["d/f", "d"] {
            let want = entries(&src.join(rel));
            assert!(
                !want.is_empty() && want[0].contains("AAAAFFFFFFFE deny"),
                "{want:?}"
            );
            assert_eq!(entries(&t.path().join("dst2").join(rel)), want, "{rel}");
        }
    }

    /// Linux: the same for a POSIX ACL; a move to another disk keeps its
    /// source then.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_copy_whose_posix_acl_cannot_follow_is_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempdir().unwrap();
        let src = t.path().join("d");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("f"), "x").unwrap();
        fs::set_permissions(src.join("f"), fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        for p in [src.join("f"), src.clone()] {
            if !crate::platform::try_test_acl(&p) {
                return;
            }
            // the test ACL shuts others out, its mask lets the group bits show
            assert_ne!(fs::metadata(&p).unwrap().permissions().mode() & 0o077, 0);
        }
        // what it may use itself stays
        fs::set_permissions(&src, fs::Permissions::from_mode(0o750)).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        for moving in [false, true] {
            let dst = t.path().join(format!("dst{moving}"));
            fs::create_dir(&dst).unwrap();
            let from = std::slice::from_ref(&src);
            let r = crate::platform::refuse_xattr_writes(|| {
                if moving {
                    move_items_with(from, &dst, &mut ctl(), &exdev)
                } else {
                    copy_items(from, &dst, &mut ctl())
                }
            });
            assert!(
                r.warnings.iter().any(|w| w.contains("ACL")),
                "{:?}",
                r.warnings
            );
            assert_eq!(mode(&dst.join("d/f")), 0o600, "{:?}", r.warnings);
            assert_eq!(mode(&dst.join("d")), 0o700);
            assert!(src.join("f").exists(), "source kept");
            assert_eq!(r.partial, usize::from(moving), "{r:?}");
        }
    }

    /// Windows: a folder whose rules do not let its owner change its times
    /// still gets its own time and rules on the copy.
    #[cfg(windows)]
    #[test]
    fn a_folder_that_refuses_attribute_changes_is_copied_whole() {
        let t = tempdir().unwrap();
        let (src, dst) = (t.path().join("d"), t.path().join("dst"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("f"), "x").unwrap();
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        crate::platform::set_dir_modified(&src, old).unwrap();
        let icacls = |p: &Path, args: &[&str]| {
            let o = std::process::Command::new("icacls")
                .arg(p)
                .args(args)
                .output();
            assert!(o.as_ref().unwrap().status.success(), "{o:?}");
        };
        let me = std::env::var("USERNAME").unwrap();
        // read, delete and nothing else
        let rule = format!("{me}:(OI)(CI)(RX,D,DC)");
        icacls(&src, &["/inheritance:r", "/grant:r", &rule]);
        let r = copy_items(std::slice::from_ref(&src), &dst, &mut ctl());
        let copy = dst.join("d");
        let time = fs::metadata(&copy).and_then(|m| m.modified());
        for p in [&src, &copy] {
            if p.exists() {
                icacls(p, &["/reset"]);
            }
        }
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        // An elevated process may change the times whatever the rules say:
        // this fails without the fix only for an ordinary one.
        assert_eq!(time.unwrap(), old);

        // the other way round: the new parent's rules refuse it
        let (open, strict) = (t.path().join("open"), t.path().join("strict"));
        fs::create_dir(&open).unwrap();
        fs::create_dir(&strict).unwrap();
        crate::platform::set_dir_modified(&open, old).unwrap();
        let full = format!("{me}:(OI)(CI)(F)");
        icacls(&open, &["/inheritance:r", "/grant:r", &full]);
        let rule = format!("{me}:(OI)(CI)(RX,WD,AD,D,DC)");
        icacls(&strict, &["/inheritance:r", "/grant:r", &rule]);
        let r = copy_items(&[open], &strict, &mut ctl());
        let time = fs::metadata(strict.join("open")).and_then(|m| m.modified());
        icacls(&strict, &["/reset"]);
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        assert_eq!(time.unwrap(), old);
    }

    /// Windows: access rules that cannot follow keep a source moved across
    /// volumes, and a copy warns.
    #[cfg(windows)]
    #[test]
    fn a_dacl_that_cannot_follow_keeps_a_moved_source() {
        let t = tempdir().unwrap();
        let dst = t.path().join("dst");
        fs::create_dir(&dst).unwrap();
        let f = t.path().join("f.txt");
        fs::write(&f, "x").unwrap();
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        let r = crate::platform::refuse_xattr_writes(|| {
            move_items_with(std::slice::from_ref(&f), &dst, &mut ctl(), &exdev)
        });
        assert!(f.exists(), "source kept");
        assert_eq!(r.partial, 1, "{r:?}");
        assert!(
            r.warnings.iter().any(|w| w.contains("DACL")),
            "{:?}",
            r.warnings
        );
    }

    #[test]
    fn move_fallback_cancelled_keeps_source() {
        let t = tempdir().unwrap();
        let src = t.path().join("big");
        let dst = t.path().join("dst");
        fs::create_dir(&dst).unwrap();
        fs::write(&src, vec![0u8; 3 * 1024 * 1024]).unwrap();
        let exdev = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        let mut c = ctl();
        c.cancel_on_progress = true;
        let r = move_items_with(std::slice::from_ref(&src), &dst, &mut c, &exdev);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert!(src.exists());
        assert!(!dst.join("big").exists());
    }

    #[test]
    fn move_other_rename_error_propagates() {
        let t = tempdir().unwrap();
        let src = t.path().join("f");
        let dst = t.path().join("dst");
        fs::create_dir(&dst).unwrap();
        fs::write(&src, "x").unwrap();
        let denied = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let e = failed(move_items_with(
            std::slice::from_ref(&src),
            &dst,
            &mut ctl(),
            &denied,
        ));
        assert_eq!(e, "f: permission denied");
        assert!(src.exists());
    }

    #[test]
    fn cross_device_detection() {
        assert!(is_cross_device(&crate::platform::test_exdev()));
        assert!(is_cross_device(&io::Error::from(
            io::ErrorKind::CrossesDevices
        )));
        assert!(!is_cross_device(&io::Error::from(io::ErrorKind::NotFound)));
    }

    #[test]
    fn make_dir_ok_and_errors() {
        let t = tempdir().unwrap();
        let p = make_dir(t.path(), "새 폴더 1").unwrap();
        assert_eq!(p, t.path().join("새 폴더 1"));
        assert!(p.is_dir());
        assert_eq!(
            make_dir(t.path(), "새 폴더 1").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        for bad in ["", "a/b", ".", ".."] {
            assert_eq!(
                make_dir(t.path(), bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad}"
            );
        }
    }

    #[test]
    fn make_file_makes_an_empty_file_and_never_replaces() {
        let t = tempdir().unwrap();
        let p = make_file(t.path(), "새 파일 1.txt").unwrap();
        assert_eq!(p, t.path().join("새 파일 1.txt"));
        assert_eq!(fs::read(&p).unwrap(), b"");
        fs::write(&p, "kept").unwrap();
        assert_eq!(
            make_file(t.path(), "새 파일 1.txt").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&p).unwrap(), b"kept");
        fs::create_dir(t.path().join("d")).unwrap();
        assert!(make_file(t.path(), "d").is_err());
        for bad in ["", "a/b", ".", ".."] {
            assert_eq!(
                make_file(t.path(), bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad}"
            );
        }
    }

    #[test]
    fn make_file_joins_a_parent_with_a_trailing_separator() {
        let t = tempdir().unwrap();
        let parent = PathBuf::from(format!(
            "{}{}",
            t.path().display(),
            std::path::MAIN_SEPARATOR
        ));
        let p = make_file(&parent, "x").unwrap();
        assert!(t.path().join("x").is_file(), "{}", p.display());
    }

    #[cfg(windows)]
    #[test]
    fn make_file_refuses_names_windows_cannot_keep() {
        let t = tempdir().unwrap();
        for bad in ["CON", "nul.txt", "a:b", "x.", "x ", "a*b"] {
            assert_eq!(
                make_file(t.path(), bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad}"
            );
        }
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn make_file_does_not_follow_a_broken_link() {
        let t = tempdir().unwrap();
        std::os::unix::fs::symlink(t.path().join("gone"), t.path().join("l")).unwrap();
        assert!(make_file(t.path(), "l").is_err());
        assert!(!t.path().join("gone").exists());
    }

    #[test]
    fn rename_ok_and_errors() {
        let t = tempdir().unwrap();
        let a = t.path().join("한글 파일.txt");
        fs::write(&a, "x").unwrap();
        fs::write(t.path().join("exists"), "y").unwrap();
        for bad in ["", "a/b", ".", ".."] {
            assert_eq!(
                rename(&a, bad).unwrap_err().kind(),
                io::ErrorKind::InvalidInput,
                "{bad}"
            );
        }
        assert_eq!(
            rename(&a, "exists").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let n = rename(&a, "새 이름.txt").unwrap();
        assert_eq!(n, t.path().join("새 이름.txt"));
        assert!(!a.exists() && n.exists());
        assert_eq!(fs::read_to_string(t.path().join("exists")).unwrap(), "y");
    }

    #[test]
    fn korean_and_space_names_copy() {
        let t = tempdir().unwrap();
        let src = t.path().join("내 문서 'q'");
        let dst = t.path().join("대상 폴더");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("가 나.txt"), "한").unwrap();
        copy_items(&[src], &dst, &mut ctl());
        assert_eq!(
            fs::read_to_string(dst.join("내 문서 'q'/가 나.txt")).unwrap(),
            "한"
        );
    }

    // ---- HDIR-12 edge cases ----

    /// Restore permissions so tempdir cleanup can delete everything.
    #[cfg(unix)]
    struct Unlock(PathBuf);
    #[cfg(unix)]
    impl Drop for Unlock {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }

    fn two_dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempdir().unwrap();
        let (s, d) = (t.path().join("s"), t.path().join("d"));
        fs::create_dir(&s).unwrap();
        fs::create_dir(&d).unwrap();
        (t, s, d)
    }

    /// The name of a file from a Mac's own programs: 133 bytes, decomposed.
    /// The temporary name beside the destination was cut inside a character,
    /// which APFS refuses (os error 92).
    #[test]
    fn a_long_hangul_name_is_copied_replaced_and_moved() {
        use unicode_normalization::UnicodeNormalization;
        let plain = "(고용노동부) 맞춤형 복지제도 운영규정과 그 밖의 아주 긴 이름의 문서.docx";
        let apart: String = plain.nfd().collect();
        assert!(plain.len() > 90 && apart.len() > 133);
        // at 100 bytes the cut falls inside a character for some of the shifts
        assert!((0..3).any(|n| !apart.is_char_boundary(100 - n)));
        for shift in 0..3 {
            for name in [plain, apart.as_str()] {
                let name = "x".repeat(shift) + name;
                let (_t, s, d) = two_dirs();
                fs::write(s.join(&name), "new").unwrap();
                let from = [s.join(&name)];
                let r = copy_items(&from, &d, &mut ctl());
                assert_eq!(r.outcome, OpOutcome::Done, "{name}: {r:?}");
                fs::write(d.join(&name), "old").unwrap();
                let r = copy_items(&from, &d, &mut Ctl::new(ConflictAction::Overwrite));
                assert_eq!(r.outcome, OpOutcome::Done, "{name}: {r:?}");
                assert_eq!(fs::read(d.join(&name)).unwrap(), b"new");
                fs::write(d.join(&name), "old").unwrap();
                let r = move_items(&from, &d, &mut Ctl::new(ConflictAction::Overwrite));
                assert_eq!(r.outcome, OpOutcome::Done, "{name}: {r:?}");
                assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "nothing is left");
            }
        }
    }

    /// The words of an error are not searched for the name: "2" and "a" are in
    /// many of them.
    #[test]
    fn a_short_name_is_named_although_the_error_holds_the_same_letters() {
        let full = io::Error::other("No space left on device (os error 28)");
        let why = |e: &io::Error, name: &str| failed_why(e, None, &Path::new("d").join(name));
        assert_eq!(why(&full, "2"), format!("2: {full}"));
        assert_eq!(why(&full, "a"), format!("a: {full}"));
        // a name cannot write over the screen
        assert!(why(&full, "x\u{1b}[2J\ny").starts_with("x?[2J?y: "));
        // this one says the path itself
        let left = io::Error::other(CleanupFailed(PathBuf::from("d/x"), String::new()));
        assert_eq!(why(&left, "x"), left.to_string());
    }

    /// The one that failed is named, also when it was the only one.
    #[cfg(unix)]
    #[test]
    fn of_several_items_the_one_that_failed_is_named() {
        let (_t, s, d) = two_dirs();
        for n in ["a", "b", "c"] {
            fs::write(s.join(n), n).unwrap();
        }
        // a folder is in the way of `b`
        fs::create_dir(d.join("b")).unwrap();
        fs::write(d.join("b/x"), "").unwrap();
        let all = ["a", "b", "c"].map(|n| s.join(n));
        type Op = fn(&[PathBuf], &Path, &mut dyn OpControl) -> OpReport;
        for op in [copy_items as Op, move_items as Op] {
            let failed = |from: &[PathBuf]| {
                let mut ctl = Ctl::new(ConflictAction::Overwrite);
                match op(from, &d, &mut ctl).outcome {
                    OpOutcome::Failed(why) => why,
                    o => panic!("{o:?}"),
                }
            };
            assert!(failed(&all).starts_with("b: "), "{}", failed(&all[1..]));
            assert!(failed(&all[1..2]).starts_with("b: "));
        }
    }

    #[test]
    fn empty_dir_copy_and_move() {
        let (_t, s, d) = two_dirs();
        let e = s.join("empty");
        fs::create_dir(&e).unwrap();
        copy_items(std::slice::from_ref(&e), &d, &mut ctl());
        assert!(d.join("empty").is_dir());
        assert_eq!(fs::read_dir(d.join("empty")).unwrap().count(), 0);
        assert!(e.exists());
        let d2 = _t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        move_items(std::slice::from_ref(&e), &d2, &mut ctl());
        assert!(d2.join("empty").is_dir());
        assert!(!e.exists());
        // EXDEV fallback path for an empty dir too.
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        let e2 = s.join("empty2");
        fs::create_dir(&e2).unwrap();
        move_items_with(std::slice::from_ref(&e2), &d2, &mut ctl(), &exdev);
        assert!(d2.join("empty2").is_dir() && !e2.exists());
    }

    #[cfg(unix)]
    #[test]
    fn readonly_source_keeps_perms_and_can_be_overwritten_twice() {
        let (_t, s, d) = two_dirs();
        let src = s.join("ro.txt");
        fs::write(&src, "v1").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o444)).unwrap();
        copy_items(std::slice::from_ref(&src), &d, &mut ctl());
        let dest = d.join("ro.txt");
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o444
        );
        assert_eq!(fs::read_to_string(&dest).unwrap(), "v1");
        // Second run: dest is read-only and must still be replaced.
        let mut c = Ctl::new(ConflictAction::Overwrite);
        assert_eq!(
            copy_items(std::slice::from_ref(&src), &d, &mut c).outcome,
            OpOutcome::Done
        );
        assert_eq!(c.conflicts.len(), 1);
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o444
        );
        // Move overwrite onto a read-only dest as well.
        fs::set_permissions(&src, fs::Permissions::from_mode(0o644)).unwrap();
        fs::write(&src, "v2").unwrap();
        move_items(
            std::slice::from_ref(&src),
            &d,
            &mut Ctl::new(ConflictAction::Overwrite),
        );
        assert_eq!(fs::read_to_string(&dest).unwrap(), "v2");
    }

    #[cfg(unix)]
    #[test]
    fn readonly_dest_dir_errors_without_panic_or_partial() {
        let (_t, s, d) = two_dirs();
        let src = s.join("f.txt");
        fs::write(&src, "x").unwrap();
        let tree = s.join("tree");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("sub/g"), "g").unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o555)).unwrap();
        let _g = Unlock(d.clone());
        if fs::File::create(d.join("probe")).is_ok() {
            return; // running as root: permissions not enforced
        }
        let e = failed(copy_items(std::slice::from_ref(&src), &d, &mut ctl()));
        assert!(e.contains("Permission denied"), "{e}");
        let e = failed(copy_items(std::slice::from_ref(&tree), &d, &mut ctl()));
        assert!(e.contains("Permission denied"), "{e}");
        let e = failed(move_items(std::slice::from_ref(&src), &d, &mut ctl()));
        assert!(e.contains("Permission denied"), "{e}");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 0);
        assert!(src.exists() && tree.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_parent_is_copied_as_link_not_followed() {
        let (_t, s, d) = two_dirs();
        let tree = s.join("tree");
        fs::create_dir_all(tree.join("a")).unwrap();
        fs::write(tree.join("a/f"), "f").unwrap();
        std::os::unix::fs::symlink("..", tree.join("a/up")).unwrap(); // -> tree
        std::os::unix::fs::symlink(&s, tree.join("abs_parent")).unwrap(); // -> s (contains tree)
        std::os::unix::fs::symlink("loop2", tree.join("loop1")).unwrap();
        std::os::unix::fs::symlink("loop1", tree.join("loop2")).unwrap();
        let tot = measure(std::slice::from_ref(&tree)).unwrap();
        assert_eq!(tot, Totals { files: 5, bytes: 1 });
        let mut c = ctl();
        copy_items(std::slice::from_ref(&tree), &d, &mut c);
        assert_eq!(c.progress, tot.bytes);
        for (l, t) in [("a/up", ".."), ("loop1", "loop2"), ("loop2", "loop1")] {
            let p = d.join("tree").join(l);
            assert!(fs::symlink_metadata(&p).unwrap().file_type().is_symlink());
            assert_eq!(fs::read_link(&p).unwrap(), PathBuf::from(t));
        }
        assert_eq!(fs::read_link(d.join("tree/abs_parent")).unwrap(), s);
        // Moving across devices also must not follow links.
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        let d2 = _t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        move_items_with(std::slice::from_ref(&tree), &d2, &mut ctl(), &exdev);
        assert!(!tree.exists());
        assert!(
            fs::symlink_metadata(d2.join("tree/a/up"))
                .unwrap()
                .is_symlink()
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_dir_as_source_is_copied_as_link() {
        let (_t, s, d) = two_dirs();
        let real = s.join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("f"), "f").unwrap();
        let lnk = s.join("lnk");
        std::os::unix::fs::symlink(&real, &lnk).unwrap();
        copy_items(std::slice::from_ref(&lnk), &d, &mut ctl());
        assert!(fs::symlink_metadata(d.join("lnk")).unwrap().is_symlink());
    }

    #[test]
    fn awkward_file_names() {
        let (_t, s, d) = two_dirs();
        // Windows rejects control characters and `" * ? < > | : \` in names.
        #[cfg(unix)]
        let names = [
            "new\nline",
            "qu\"ote",
            "-dash",
            "--rf",
            "-",
            "tab\tname",
            "it's $HOME `x`",
        ];
        #[cfg(windows)]
        let names = ["-dash", "--rf", "-", "it's $HOME `x`", "sp ace"];
        let mut srcs = vec![];
        for n in names {
            let p = s.join(n);
            fs::write(&p, n).unwrap();
            srcs.push(p);
        }
        #[cfg(unix)]
        let (dir_name, inner_name, odd_dir, odd_file) =
            ("-dir\n\"q\"", "-in\nner", "-x\ny", "--z\"");
        #[cfg(windows)]
        let (dir_name, inner_name, odd_dir, odd_file) = ("-dir 'q'", "-in ner", "-x y", "--z'");
        let dir = s.join(dir_name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(inner_name), "i").unwrap();
        srcs.push(dir);
        let tot = measure(&srcs).unwrap();
        let mut c = ctl();
        copy_items(&srcs, &d, &mut c);
        assert_eq!(c.progress, tot.bytes);
        for n in names {
            assert_eq!(fs::read_to_string(d.join(n)).unwrap(), n);
        }
        assert_eq!(
            fs::read_to_string(d.join(format!("{dir_name}/{inner_name}"))).unwrap(),
            "i"
        );
        let d2 = _t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        move_items(&srcs, &d2, &mut ctl());
        assert_eq!(fs::read_to_string(d2.join(names[0])).unwrap(), names[0]);
        assert!(!s.join("-dash").exists());
        // make_dir / rename accept these as plain names.
        let m = make_dir(&d2, odd_dir).unwrap();
        assert!(m.is_dir());
        let r = rename(&m, odd_file).unwrap();
        assert!(r.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn measure_matches_bytes_copied_with_symlinks() {
        let (_t, s, d) = two_dirs();
        let tree = s.join("t");
        fs::create_dir_all(tree.join("x/y")).unwrap();
        fs::write(tree.join("big"), vec![3u8; 1_500_000]).unwrap();
        fs::write(tree.join("x/y/small"), "abc").unwrap();
        fs::write(tree.join("x/empty"), "").unwrap();
        std::os::unix::fs::symlink("big", tree.join("l1")).unwrap();
        std::os::unix::fs::symlink("/nonexistent/dangling", tree.join("x/dangling")).unwrap();
        std::os::unix::fs::symlink("x", tree.join("dirlink")).unwrap();
        let tot = measure(std::slice::from_ref(&tree)).unwrap();
        assert_eq!(
            tot,
            Totals {
                files: 6,
                bytes: 1_500_003
            }
        );
        let mut c = ctl();
        copy_items(&[tree], &d, &mut c);
        assert_eq!(c.progress, tot.bytes);
        assert_eq!(c.done.len() as u64, tot.files);
    }

    #[test]
    fn deep_nesting_50_levels() {
        let (_t, s, d) = two_dirs();
        let mut deep = s.join("root");
        for i in 0..50 {
            deep = deep.join(format!("l{i}"));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("leaf"), "leaf").unwrap();
        let root = s.join("root");
        let tot = measure(std::slice::from_ref(&root)).unwrap();
        assert_eq!(tot, Totals { files: 1, bytes: 4 });
        let mut c = ctl();
        let r = copy_items(std::slice::from_ref(&root), &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
        let mut copied = d.join("root");
        for i in 0..50 {
            copied = copied.join(format!("l{i}"));
        }
        assert_eq!(fs::read_to_string(copied.join("leaf")).unwrap(), "leaf");
        let d2 = _t.path().join("d2");
        fs::create_dir(&d2).unwrap();
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        move_items_with(std::slice::from_ref(&root), &d2, &mut ctl(), &exdev);
        assert!(!root.exists());
        assert!(d2.join("root/l0").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn readonly_source_dir_copies_contents() {
        let (_t, s, d) = two_dirs();
        let src = s.join("rod");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("f"), "x").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o555)).unwrap();
        let _g = Unlock(src.clone());
        copy_items(std::slice::from_ref(&src), &d, &mut ctl());
        assert_eq!(fs::read_to_string(d.join("rod/f")).unwrap(), "x");
        assert_eq!(
            fs::metadata(d.join("rod")).unwrap().permissions().mode() & 0o777,
            0o555
        );
        let _g2 = Unlock(d.join("rod"));
    }

    // ---- review fixes (phase A: old API) ----

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn overwrite_then_cancel_keeps_original_and_no_temp() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("big"), vec![7u8; 3 * 1024 * 1024]).unwrap();
        fs::write(d.join("big"), "ORIGINAL").unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        c.cancel_on_progress = true;
        assert_eq!(
            copy_items(&[s.join("big")], &d, &mut c).outcome,
            OpOutcome::Cancelled
        );
        assert_eq!(fs::read_to_string(d.join("big")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["big"]);
    }

    #[cfg(unix)]
    #[test]
    fn overwrite_with_unreadable_source_keeps_original() {
        let (_t, s, d) = two_dirs();
        let src = s.join("f");
        fs::write(&src, "new").unwrap();
        fs::write(d.join("f"), "ORIGINAL").unwrap();
        fs::set_permissions(&src, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&src).is_ok() {
            return; // root
        }
        let mut c = Ctl::new(ConflictAction::Overwrite);
        assert!(copy_items(std::slice::from_ref(&src), &d, &mut c).outcome != OpOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["f"]);
    }

    #[test]
    fn plain_copy_cancel_leaves_nothing_under_any_name() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("big"), vec![1u8; 3 * 1024 * 1024]).unwrap();
        let mut c = ctl();
        c.cancel_on_progress = true;
        copy_items(&[s.join("big")], &d, &mut c);
        assert!(names(&d).is_empty());
    }

    #[test]
    fn move_overwrite_rename_failure_keeps_dest() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("f"), "new").unwrap();
        fs::write(d.join("f"), "ORIGINAL").unwrap();
        let denied = |_: &Path, _: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied));
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let _ = move_items_with(&[s.join("f")], &d, &mut c, &denied);
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "ORIGINAL");
        assert_eq!(fs::read_to_string(s.join("f")).unwrap(), "new");
    }

    #[cfg(unix)]
    #[test]
    fn fifo_in_tree_is_skipped_not_opened() {
        let (_t, s, d) = two_dirs();
        let tree = s.join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("reg"), "r").unwrap();
        let st = std::process::Command::new("mkfifo")
            .arg(tree.join("pipe"))
            .status();
        assert!(matches!(st, Ok(st) if st.success()), "mkfifo failed");
        let (tx, rx) = std::sync::mpsc::channel();
        let (t2, d2) = (tree.clone(), d.clone());
        std::thread::spawn(move || {
            let r = copy_items(&[t2], &d2, &mut ctl());
            let _ = tx.send(r.outcome == OpOutcome::Done);
        });
        let ok = rx.recv_timeout(Duration::from_secs(30));
        assert_eq!(ok, Ok(true), "copy hung on or failed with FIFO");
        assert_eq!(fs::read_to_string(d.join("tree/reg")).unwrap(), "r");
        assert!(!d.join("tree/pipe").exists());
    }

    #[test]
    fn rename_case_only_change() {
        let t = tempdir().unwrap();
        let a = t.path().join("foo");
        fs::write(&a, "x").unwrap();
        let n = rename(&a, "Foo").unwrap();
        assert_eq!(names(t.path()), vec!["Foo"]);
        assert_eq!(fs::read_to_string(n).unwrap(), "x");
    }

    #[test]
    fn case_only_rename_never_clobbers_predicted_temp_name() {
        let t = tempdir().unwrap();
        let a = t.path().join("foo");
        fs::write(&a, "x").unwrap();
        let taken = t.path().join(".taken-tmp");
        fs::write(&taken, "PRECIOUS").unwrap();
        let free = t.path().join(".free-tmp");
        let mut names = vec![taken.clone(), free].into_iter();
        case_only_two_step(&a, &t.path().join("Foo"), &mut || names.next().unwrap()).unwrap();
        assert_eq!(fs::read_to_string(&taken).unwrap(), "PRECIOUS");
        assert_eq!(fs::read_to_string(t.path().join("Foo")).unwrap(), "x");
        assert!(!t.path().join(".free-tmp").exists());
    }

    #[test]
    fn copy_dir_with_skipped_child_is_partial() {
        let (_t, s, d) = two_dirs();
        fs::create_dir_all(s.join("x/sub")).unwrap();
        fs::write(s.join("x/sub/f"), "new").unwrap();
        fs::create_dir_all(d.join("x/sub")).unwrap();
        fs::write(d.join("x/sub/f"), "old").unwrap();
        let mut c = SkipChild {
            intruder: None,
            asked: 0,
        };
        let r = copy_items(&[s.join("x")], &d, &mut c);
        assert_eq!(fs::read_to_string(d.join("x/sub/f")).unwrap(), "old");
        assert_eq!((r.copied, r.partial), (0, 1));
        assert!(r.done_sources.is_empty());
    }

    // ---- review fixes (phase B: OpReport API) ----

    #[test]
    fn report_move_records_pairs_and_overwrites() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("a"), "A").unwrap();
        fs::write(s.join("b"), "B").unwrap();
        fs::write(d.join("b"), "OLD").unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = move_items(&[s.join("a"), s.join("b")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(
            r.moved,
            vec![(s.join("a"), d.join("a")), (s.join("b"), d.join("b"))]
        );
        assert_eq!((r.overwritten, r.skipped, r.copied), (1, 0, 2));
    }

    #[test]
    fn report_merge_records_children_not_parent() {
        let (_t, s, d) = two_dirs();
        fs::create_dir_all(s.join("x/sub")).unwrap();
        fs::create_dir_all(d.join("x")).unwrap();
        fs::write(s.join("x/a"), "A").unwrap();
        fs::write(s.join("x/sub/b"), "B").unwrap();
        fs::write(d.join("x/keep"), "K").unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = move_items(&[s.join("x")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        let mut m = r.moved.clone();
        m.sort();
        assert_eq!(
            m,
            vec![
                (s.join("x/a"), d.join("x/a")),
                (s.join("x/sub"), d.join("x/sub"))
            ]
        );
        assert!(!s.join("x").exists());
        assert_eq!(fs::read_to_string(d.join("x/keep")).unwrap(), "K");
    }

    #[test]
    fn report_failed_keeps_partial_progress_and_validation_is_failed() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("a"), "A").unwrap();
        fs::write(s.join("b"), "B").unwrap();
        let flaky = |a: &Path, b: &Path| {
            if a.ends_with("b") {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                fs::rename(a, b)
            }
        };
        let r = move_items_with(&[s.join("a"), s.join("b")], &d, &mut ctl(), &flaky);
        assert!(matches!(r.outcome, OpOutcome::Failed(_)));
        assert_eq!(r.moved, vec![(s.join("a"), d.join("a"))]);
        assert_eq!(r.copied, 1);
        let r = copy_items(&[s.join("missing")], &d, &mut ctl());
        assert!(matches!(r.outcome, OpOutcome::Failed(_)));
        assert!(r.moved.is_empty());
    }

    #[test]
    fn report_counts_skips_and_special_files() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("a"), "A").unwrap();
        fs::write(d.join("a"), "OLD").unwrap();
        let r = copy_items(&[s.join("a")], &d, &mut Ctl::new(ConflictAction::Skip));
        assert_eq!((r.skipped, r.copied, r.overwritten), (1, 0, 0));
        let r = copy_items(&[s.join("a")], &d, &mut Ctl::new(ConflictAction::Overwrite));
        assert_eq!((r.skipped, r.copied, r.overwritten), (0, 1, 1));
    }

    #[test]
    fn measure_cancellable_stops_early() {
        let (_t, s, _d) = two_dirs();
        fs::write(s.join("a"), "A").unwrap();
        assert_eq!(
            measure_cancellable(std::slice::from_ref(&s), &|| true).unwrap(),
            None
        );
        assert_eq!(
            measure_cancellable(&[s], &|| false).unwrap(),
            Some(Totals { files: 1, bytes: 1 })
        );
    }

    #[test]
    fn move_path_exdev_falls_back_and_never_overwrites() {
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("dir")).unwrap();
        fs::write(s.join("dir/f"), "x").unwrap();
        let exdev = |_: &Path, _: &Path| Err(crate::platform::test_exdev());
        move_path_with(
            &s.join("dir"),
            &d.join("dir"),
            &exdev,
            &rename_noreplace,
            &remove_source,
        )
        .unwrap();
        assert_eq!(fs::read_to_string(d.join("dir/f")).unwrap(), "x");
        assert!(!s.join("dir").exists());
        fs::write(s.join("f"), "n").unwrap();
        fs::write(d.join("f"), "KEEP").unwrap();
        assert!(
            move_path_with(
                &s.join("f"),
                &d.join("f"),
                &exdev,
                &rename_noreplace,
                &remove_source
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "KEEP");
        assert!(s.join("f").exists());
    }

    // ---- round 2 ----

    #[test]
    fn rename_noreplace_file_ok_and_never_clobbers() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("a"), "A").unwrap();
        rename_noreplace(&s.join("a"), &d.join("a")).unwrap();
        assert_eq!(fs::read_to_string(d.join("a")).unwrap(), "A");
        assert!(!s.join("a").exists());
        fs::write(s.join("a"), "NEW").unwrap();
        let e = rename_noreplace(&s.join("a"), &d.join("a")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(d.join("a")).unwrap(), "A");
        assert_eq!(fs::read_to_string(s.join("a")).unwrap(), "NEW");
    }

    #[test]
    fn rename_noreplace_dirs() {
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::write(s.join("x/f"), "1").unwrap();
        rename_noreplace(&s.join("x"), &d.join("x")).unwrap();
        assert_eq!(fs::read_to_string(d.join("x/f")).unwrap(), "1");
        // Even an empty target dir is not replaced.
        fs::create_dir(s.join("x")).unwrap();
        let e = rename_noreplace(&s.join("x"), &d.join("x")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert!(s.join("x").exists() && d.join("x/f").exists());
    }

    fn denied(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    }

    fn exdev_err(_: &Path, _: &Path) -> io::Result<()> {
        Err(crate::platform::test_exdev())
    }

    fn dir_over_file_setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let (t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::write(s.join("x/f"), "inner").unwrap();
        fs::write(d.join("x"), "ORIGINAL").unwrap();
        (t, s, d)
    }

    #[test]
    fn move_dir_over_file_rename_failure_keeps_file() {
        let (_t, s, d) = dir_over_file_setup();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = move_items_with(&[s.join("x")], &d, &mut c, &denied);
        assert!(matches!(r.outcome, OpOutcome::Failed(_)));
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["x"]);
        assert!(s.join("x/f").exists());
    }

    #[test]
    fn move_dir_over_file_exdev_cancel_keeps_file() {
        let (_t, s, d) = dir_over_file_setup();
        fs::write(s.join("x/big"), vec![1u8; 3 * 1024 * 1024]).unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        c.cancel_on_progress = true;
        let r = move_items_with(&[s.join("x")], &d, &mut c, &exdev_err);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["x"]);
        assert!(s.join("x/f").exists() && s.join("x/big").exists());
    }

    #[test]
    fn move_dir_over_file_success_leaves_no_backup() {
        let (_t, s, d) = dir_over_file_setup();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = move_items(&[s.join("x")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("x/f")).unwrap(), "inner");
        assert_eq!(names(&d), vec!["x"]);
        assert_eq!(r.overwritten, 1);
    }

    #[test]
    fn copy_dir_over_file_cancel_keeps_file() {
        let (_t, s, d) = dir_over_file_setup();
        fs::write(s.join("x/big"), vec![1u8; 3 * 1024 * 1024]).unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        c.cancel_on_progress = true;
        let r = copy_items(&[s.join("x")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["x"]);
        assert_eq!(r.tops, Tops::default(), "nothing of it is there");
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_over_file_failure_keeps_file() {
        let (_t, s, d) = dir_over_file_setup();
        let bad = s.join("x/bad");
        fs::write(&bad, "secret").unwrap();
        fs::set_permissions(&bad, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::File::open(&bad).is_ok() {
            return; // root
        }
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = copy_items(&[s.join("x")], &d, &mut c);
        assert!(matches!(r.outcome, OpOutcome::Failed(_)));
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["x"]);
        assert_eq!(r.tops, Tops::default(), "nothing of it is there");
    }

    #[test]
    fn copy_dir_over_file_success_leaves_no_backup() {
        let (_t, s, d) = dir_over_file_setup();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = copy_items(&[s.join("x")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("x/f")).unwrap(), "inner");
        assert_eq!(names(&d), vec!["x"]);
        assert_eq!(r.overwritten, 1);
    }

    #[test]
    fn move_path_cleanup_failure_keeps_both_copies() {
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("dir")).unwrap();
        fs::write(s.join("dir/a"), "A").unwrap();
        fs::write(s.join("dir/b"), "B").unwrap();
        // Removes one file, then fails: a partial cleanup.
        let partial_remove = |p: &Path| {
            fs::remove_file(p.join("a"))?;
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        };
        let e = move_path_with(
            &s.join("dir"),
            &d.join("dir"),
            &exdev_err,
            &rename_noreplace,
            &partial_remove,
        )
        .unwrap_err();
        let cf = e
            .get_ref()
            .and_then(|x| x.downcast_ref::<CleanupFailed>())
            .expect("CleanupFailed error");
        assert_eq!(cf.0, s.join("dir"));
        assert_eq!(fs::read_to_string(d.join("dir/a")).unwrap(), "A");
        assert_eq!(fs::read_to_string(d.join("dir/b")).unwrap(), "B");
        assert!(s.join("dir/b").exists());
    }

    #[test]
    fn move_path_exdev_intruder_at_dest_is_never_deleted() {
        for dir in [false, true] {
            let (_t, s, d) = two_dirs();
            if dir {
                fs::create_dir(s.join("x")).unwrap();
                fs::write(s.join("x/f"), "src").unwrap();
            } else {
                fs::write(s.join("x"), "src").unwrap();
            }
            let dest = d.join("x");
            // The destination appears after the copy, before the final rename.
            let intrude = |from: &Path, to: &Path| {
                if dir {
                    fs::create_dir(to).unwrap();
                    fs::write(to.join("keep"), "INTRUDER").unwrap();
                } else {
                    fs::write(to, "INTRUDER").unwrap();
                }
                rename_noreplace(from, to)
            };
            let e = move_path_with(&s.join("x"), &dest, &exdev_err, &intrude, &remove_source)
                .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "dir={dir}");
            if dir {
                assert_eq!(fs::read_to_string(dest.join("keep")).unwrap(), "INTRUDER");
                assert_eq!(fs::read_to_string(s.join("x/f")).unwrap(), "src");
            } else {
                assert_eq!(fs::read_to_string(&dest).unwrap(), "INTRUDER");
                assert_eq!(fs::read_to_string(s.join("x")).unwrap(), "src");
            }
            assert_eq!(names(&d), vec!["x"], "no temp leftovers");
        }
    }

    #[cfg(unix)]
    struct ModeProbe {
        dir: PathBuf,
        seen: Vec<u32>,
    }
    #[cfg(unix)]
    impl OpControl for ModeProbe {
        fn on_progress(&mut self, _: u64, _: &Path) {
            for e in fs::read_dir(&self.dir).unwrap() {
                let e = e.unwrap();
                if e.file_name().to_string_lossy().starts_with(".hdir-tmp-") {
                    self.seen
                        .push(e.metadata().unwrap().permissions().mode() & 0o777);
                }
            }
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Cancel
        }
    }

    #[cfg(unix)]
    #[test]
    fn temp_file_is_private_until_complete() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("f"), "data").unwrap();
        fs::set_permissions(s.join("f"), fs::Permissions::from_mode(0o644)).unwrap();
        let mut p = ModeProbe {
            dir: d.clone(),
            seen: vec![],
        };
        assert_eq!(
            copy_items(&[s.join("f")], &d, &mut p).outcome,
            OpOutcome::Done
        );
        assert!(!p.seen.is_empty());
        assert!(p.seen.iter().all(|m| m & 0o077 == 0), "{:?}", p.seen);
        let m = fs::metadata(d.join("f")).unwrap().permissions().mode() & 0o777;
        assert_eq!(m, 0o644);
    }

    #[test]
    fn merge_move_of_empty_dir_records_removed_dir() {
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::create_dir(d.join("x")).unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = move_items(&[s.join("x")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(!s.join("x").exists());
        assert_eq!(r.removed_dirs, vec![s.join("x")]);
    }

    #[cfg(unix)]
    #[test]
    fn exdev_move_with_skipped_special_file_is_partial() {
        let (_t, s, d) = two_dirs();
        let tree = s.join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("reg"), "r").unwrap();
        let st = std::process::Command::new("mkfifo")
            .arg(tree.join("pipe"))
            .status();
        assert!(matches!(st, Ok(st) if st.success()), "mkfifo failed");
        let r = move_items_with(std::slice::from_ref(&tree), &d, &mut ctl(), &exdev_err);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!((r.copied, r.partial), (0, 1));
        assert!(r.moved.is_empty());
        assert!(tree.join("reg").exists());
        assert!(tree.join("pipe").exists());
    }

    // ---- round-5 review fixes ----

    #[test]
    fn park_aside_never_overwrites_existing_backup_name() {
        let (_t, _s, d) = two_dirs();
        let dest = d.join("x");
        fs::write(&dest, "ORIGINAL").unwrap();
        let taken = d.join("taken");
        fs::write(&taken, "OTHER").unwrap();
        let fresh = d.join("fresh");
        let mut names_iter = vec![taken.clone(), fresh.clone()].into_iter();
        let b = park_aside_with(&dest, &mut || names_iter.next().unwrap()).unwrap();
        assert_eq!(b, fresh);
        assert_eq!(fs::read_to_string(&taken).unwrap(), "OTHER");
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "ORIGINAL");
        assert!(!dest.exists());
    }

    #[test]
    fn park_aside_gives_up_after_bounded_attempts() {
        let (_t, _s, d) = two_dirs();
        let dest = d.join("x");
        fs::write(&dest, "ORIGINAL").unwrap();
        let taken = d.join("taken");
        fs::write(&taken, "OTHER").unwrap();
        let mut calls = 0;
        let e = park_aside_with(&dest, &mut || {
            calls += 1;
            taken.clone()
        })
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert!(calls <= 32, "unbounded: {calls}");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "ORIGINAL");
        assert_eq!(fs::read_to_string(&taken).unwrap(), "OTHER");
    }

    #[cfg(unix)]
    #[test]
    fn copy_dir_over_file_with_fifo_child_restores_backup_as_partial() {
        let (_t, s, d) = dir_over_file_setup();
        let st = std::process::Command::new("mkfifo")
            .arg(s.join("x/pipe"))
            .status();
        assert!(matches!(st, Ok(st) if st.success()), "mkfifo failed");
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = copy_items(&[s.join("x")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["x"]);
        assert_eq!((r.copied, r.partial, r.overwritten), (0, 1, 0));
        assert!(!r.warnings.is_empty());
    }

    /// First conflict (the top-level one) overwrites, later ones skip; creates
    /// `intruder` on the first progress callback.
    struct SkipChild {
        intruder: Option<PathBuf>,
        asked: usize,
    }
    impl OpControl for SkipChild {
        fn on_progress(&mut self, _: u64, _: &Path) {
            if let Some(p) = self.intruder.take() {
                fs::write(p, "INTRUDER").unwrap();
            }
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            self.asked += 1;
            if self.asked == 1 {
                ConflictAction::Overwrite
            } else {
                ConflictAction::Skip
            }
        }
    }

    #[test]
    fn copy_dir_over_file_with_skipped_child_restores_backup_as_partial() {
        let (_t, s, d) = dir_over_file_setup();
        let mut c = SkipChild {
            intruder: Some(d.join("x/f")),
            asked: 0,
        };
        let r = copy_items(&[s.join("x")], &d, &mut c);
        assert_eq!(c.asked, 2);
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "ORIGINAL");
        assert_eq!(names(&d), vec!["x"]);
        assert_eq!((r.copied, r.partial, r.overwritten), (0, 1, 0));
        assert!(!r.warnings.is_empty());
    }

    // ---- round-3 review fixes ----

    /// Runs `f` on the first progress callback (simulates a concurrent change).
    struct Hook {
        f: Option<Box<dyn FnOnce()>>,
        action: ConflictAction,
        conflicts: Vec<PathBuf>,
    }
    impl Hook {
        fn new(action: ConflictAction, f: impl FnOnce() + 'static) -> Self {
            Hook {
                f: Some(Box::new(f)),
                action,
                conflicts: vec![],
            }
        }
    }
    impl OpControl for Hook {
        fn on_progress(&mut self, _: u64, _: &Path) {
            if let Some(f) = self.f.take() {
                f();
            }
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, d: &Path) -> ConflictAction {
            self.conflicts.push(d.to_path_buf());
            self.action
        }
    }

    /// HDIR-72: the ACL of a copy, as icacls prints it without the path.
    #[cfg(windows)]
    fn acl_of(p: &Path) -> Vec<String> {
        // icacls prints in the console code page, not UTF-8: run it on the
        // bare name so a non-ASCII parent folder (a Korean user profile)
        // does not end up in the output, where it could not be stripped.
        let name = p.file_name().unwrap();
        let out = std::process::Command::new("icacls")
            .current_dir(p.parent().unwrap())
            .arg(name)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let shown = name.to_string_lossy().into_owned();
        text.lines()
            .map(|l| l.replacen(&shown, "", 1).trim().to_string())
            .filter(|l| l.contains(':') && l.contains('('))
            .collect()
    }

    #[cfg(windows)]
    #[test]
    fn copies_keep_their_windows_access_rules() {
        let (_t, s, d) = two_dirs();
        let user = std::env::var("USERNAME").unwrap();
        let icacls = |args: &[&str]| {
            let st = std::process::Command::new("icacls")
                .args(args)
                .output()
                .unwrap();
            assert!(st.status.success(), "{st:?}");
        };
        // protected: no inheritance, only the user
        let locked = s.join("locked.txt");
        fs::write(&locked, "x").unwrap();
        icacls(&[
            locked.to_str().unwrap(),
            "/inheritance:r",
            "/grant:r",
            &format!("{user}:(F)"),
        ]);
        // inheriting, plus one explicit rule
        let open = s.join("open.txt");
        fs::write(&open, "y").unwrap();
        // Everyone by SID: the name is translated on other Windows languages
        icacls(&[open.to_str().unwrap(), "/grant", "*S-1-1-0:(R)"]);
        // a protected folder, with a file that inherits from it
        let dir = s.join("vault");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("in.txt"), "z").unwrap();
        let rule = format!("{user}:(OI)(CI)(F)");
        icacls(&[dir.to_str().unwrap(), "/inheritance:r", "/grant:r", &rule]);
        let all = [locked.clone(), open.clone(), dir.clone()];
        let r = copy_items(&all, &d, &mut ctl());
        assert_eq!(acl_of(&d.join("vault")), acl_of(&dir), "a folder too");
        assert_eq!(
            acl_of(&d.join("vault").join("in.txt")),
            acl_of(&dir.join("in.txt")),
            "inherited from the copied folder"
        );
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        assert_eq!(
            acl_of(&d.join("locked.txt")),
            acl_of(&locked),
            "the same restricted rules"
        );
        // the explicit rule, compared by SID (WD: Everyone)
        let (own, _) = aces(&sddl(&d.join("open.txt")));
        assert_eq!(own, aces(&sddl(&open)).0, "explicit rules kept");
        assert!(own.iter().any(|a| a.ends_with(";;;WD)")), "{own:?}");
    }

    /// The DACL of `p` in SDDL (SIDs, not names).
    #[cfg(windows)]
    fn sddl(p: &Path) -> String {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::{
            ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
            SDDL_REVISION_1, SE_FILE_OBJECT,
        };
        use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
        let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: valid wide string and out pointers; freed below.
        let r = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(r, 0, "GetNamedSecurityInfoW {r}");
        let mut text: *mut u16 = std::ptr::null_mut();
        let mut len = 0u32;
        // SAFETY: `sd` came from the call above; `text` is freed below.
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                &mut len,
            )
        };
        assert_ne!(ok, 0, "{}", io::Error::last_os_error());
        // SAFETY: `text` holds `len` UTF-16 units including the NUL.
        let out = String::from_utf16_lossy(unsafe {
            std::slice::from_raw_parts(text, len.saturating_sub(1) as usize)
        });
        unsafe {
            LocalFree(text.cast());
            LocalFree(sd);
        }
        out
    }

    /// (explicit ACEs, inherited ACEs) of an SDDL DACL, plus whether it is
    /// protected, as `("P" in the flags)`.
    #[cfg(windows)]
    fn aces(sddl: &str) -> (Vec<String>, Vec<String>) {
        let d = sddl.split_once("D:").map_or("", |(_, d)| d);
        let d = d.split_once("S:").map_or(d, |(d, _)| d);
        let mut own = Vec::new();
        let mut inherited = Vec::new();
        for ace in d.split('(').skip(1) {
            let ace = format!("({}", ace.trim_end_matches(')'));
            let flags = ace.split(';').nth(1).unwrap_or("");
            if flags.contains("ID") {
                inherited.push(format!("{ace})"));
            } else {
                own.push(format!("{ace})"));
            }
        }
        own.sort();
        inherited.sort();
        (own, inherited)
    }

    /// A copied file that inherits keeps its own explicit rules, inherits
    /// from the destination folder and drops what it inherited from the
    /// source folder.
    #[cfg(windows)]
    #[test]
    fn a_copy_inherits_from_its_new_folder_not_the_old_one() {
        let (_t, s, d) = two_dirs();
        let icacls = |args: &[&str]| {
            let st = std::process::Command::new("icacls")
                .args(args)
                .output()
                .unwrap();
            assert!(st.status.success(), "{st:?}");
        };
        // source folder: Event Log Readers (ER) inherit read (Power Users is missing on Home); destination: Guests (BG)
        icacls(&[s.to_str().unwrap(), "/grant", "*S-1-5-32-573:(OI)(CI)(R)"]);
        icacls(&[d.to_str().unwrap(), "/grant", "*S-1-5-32-546:(OI)(CI)(R)"]);
        let f = s.join("f.txt");
        fs::write(&f, "x").unwrap();
        icacls(&[f.to_str().unwrap(), "/grant", "*S-1-1-0:(R)"]);
        let (_, from_old) = aces(&sddl(&f));
        assert!(
            from_old.iter().any(|a| a.ends_with(";;;ER)")),
            "{from_old:?}"
        );
        let r = copy_items(std::slice::from_ref(&f), &d, &mut ctl());
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        let copy = sddl(&d.join("f.txt"));
        let (own, inherited) = aces(&copy);
        assert_eq!(own, aces(&sddl(&f)).0, "explicit rules kept: {copy}");
        assert!(inherited.iter().any(|a| a.ends_with(";;;BG)")), "{copy}");
        assert!(!inherited.iter().any(|a| a.ends_with(";;;ER)")), "{copy}");
        let flags = copy.split_once("D:").map_or("", |(_, d)| d);
        assert!(
            !flags.split('(').next().unwrap_or("").contains('P'),
            "not protected: {copy}"
        );
    }

    /// HDIR-63: once a source folder is being copied, swapping it (or a
    /// folder inside it) for a symlink must not pull files from elsewhere.
    #[cfg(unix)]
    #[test]
    fn a_source_folder_swapped_for_a_link_mid_copy_copies_nothing_from_outside() {
        let (t, s, d) = two_dirs();
        let outside = t.path().join("outside");
        for dir in [
            s.join("tree"),
            s.join("tree/sub"),
            outside.clone(),
            outside.join("sub"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        for i in 0..6 {
            fs::write(s.join(format!("tree/f{i}")), "orig").unwrap();
            fs::write(s.join(format!("tree/sub/g{i}")), "orig").unwrap();
            fs::write(outside.join(format!("f{i}")), "SECRET").unwrap();
            fs::write(outside.join(format!("sub/g{i}")), "SECRET").unwrap();
        }
        let (tree, moved) = (s.join("tree"), s.join("tree.old"));
        let mut c = Hook::new(ConflictAction::Cancel, move || {
            // after the first chunk: the folder being copied becomes a link
            fs::rename(&tree, &moved).unwrap();
            std::os::unix::fs::symlink(&outside, &tree).unwrap();
        });
        let r = copy_items(&[s.join("tree")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done, "{:?}", r.warnings);
        let mut leaked = vec![];
        let mut todo = vec![d.join("tree")];
        while let Some(p) = todo.pop() {
            for e in fs::read_dir(&p).unwrap() {
                let e = e.unwrap();
                if e.file_type().unwrap().is_dir() {
                    todo.push(e.path());
                } else if fs::read(e.path()).unwrap() == b"SECRET" {
                    leaked.push(e.path());
                }
            }
        }
        assert!(
            leaked.is_empty(),
            "copied from outside the source: {leaked:?}"
        );
        assert_eq!(fs::read(d.join("tree/sub/g0")).unwrap(), b"orig");
    }

    #[test]
    fn dest_appearing_mid_copy_asks_and_skip_keeps_intruder() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("f"), "NEW").unwrap();
        let dest = d.join("f");
        let dc = dest.clone();
        let mut h = Hook::new(ConflictAction::Skip, move || {
            fs::write(dc, "INTRUDER").unwrap()
        });
        let r = copy_items(&[s.join("f")], &d, &mut h);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(h.conflicts, vec![dest.clone()]);
        assert_eq!(fs::read_to_string(&dest).unwrap(), "INTRUDER");
        assert_eq!((r.skipped, r.copied, r.overwritten), (1, 0, 0));
        assert_eq!(names(&d), vec!["f"]);
    }

    #[test]
    fn dest_appearing_mid_copy_overwrite_and_cancel() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("f"), "NEW").unwrap();
        let dc = d.join("f");
        let mut h = Hook::new(ConflictAction::Overwrite, move || {
            fs::write(dc, "X").unwrap()
        });
        let r = copy_items(&[s.join("f")], &d, &mut h);
        assert_eq!((r.copied, r.overwritten), (1, 1));
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "NEW");
        assert_eq!(names(&d), vec!["f"]);

        fs::remove_file(d.join("f")).unwrap();
        let dc = d.join("f");
        let mut h = Hook::new(ConflictAction::Cancel, move || fs::write(dc, "X").unwrap());
        let r = copy_items(&[s.join("f")], &d, &mut h);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "X");
        assert_eq!(names(&d), vec!["f"]);
    }

    #[test]
    fn dest_appearing_mid_exdev_move_skip_keeps_both() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("f"), "NEW").unwrap();
        let dc = d.join("f");
        let mut h = Hook::new(ConflictAction::Skip, move || {
            fs::write(dc, "INTRUDER").unwrap()
        });
        let r = move_items_with(&[s.join("f")], &d, &mut h, &exdev_err);
        assert_eq!(h.conflicts, vec![d.join("f")]);
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "INTRUDER");
        assert_eq!(fs::read_to_string(s.join("f")).unwrap(), "NEW");
        assert!(r.moved.is_empty());
        assert_eq!(names(&d), vec!["f"]);
    }

    #[cfg(unix)]
    struct DirProbe {
        dir: PathBuf,
        seen: Vec<u32>,
    }
    #[cfg(unix)]
    impl OpControl for DirProbe {
        fn on_progress(&mut self, _: u64, _: &Path) {
            if let Ok(m) = fs::metadata(&self.dir) {
                self.seen.push(m.permissions().mode() & 0o777);
            }
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, _: &Path) -> ConflictAction {
            ConflictAction::Cancel
        }
    }

    #[cfg(unix)]
    #[test]
    fn copied_dir_is_private_until_complete() {
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::write(s.join("x/f"), "data").unwrap();
        fs::set_permissions(s.join("x"), fs::Permissions::from_mode(0o755)).unwrap();
        let mut p = DirProbe {
            dir: d.join("x"),
            seen: vec![],
        };
        assert_eq!(
            copy_items(&[s.join("x")], &d, &mut p).outcome,
            OpOutcome::Done
        );
        assert!(!p.seen.is_empty());
        assert!(p.seen.iter().all(|m| m & 0o077 == 0), "{:?}", p.seen);
        let m = fs::metadata(d.join("x")).unwrap().permissions().mode() & 0o777;
        assert_eq!(m, 0o755);
    }

    #[test]
    fn merge_with_skipped_child_is_partial_and_keeps_source() {
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::create_dir(d.join("x")).unwrap();
        fs::write(s.join("x/a"), "A").unwrap();
        fs::write(d.join("x/a"), "OLD").unwrap();
        // The directory conflict is answered Overwrite, the file conflict Skip.
        struct Seq(Vec<ConflictAction>);
        impl OpControl for Seq {
            fn on_progress(&mut self, _: u64, _: &Path) {}
            fn is_cancelled(&self) -> bool {
                false
            }
            fn on_conflict(&mut self, _: &Path) -> ConflictAction {
                self.0.remove(0)
            }
        }
        let mut c = Seq(vec![ConflictAction::Overwrite, ConflictAction::Skip]);
        let r = move_items(&[s.join("x")], &d, &mut c);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!((r.copied, r.partial, r.skipped), (0, 1, 1));
        assert!(r.removed_dirs.is_empty());
        assert_eq!(fs::read_to_string(s.join("x/a")).unwrap(), "A");
        assert_eq!(fs::read_to_string(d.join("x/a")).unwrap(), "OLD");
    }

    #[cfg(unix)]
    #[test]
    fn merge_with_unremovable_source_dir_is_partial_with_warning() {
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::create_dir(d.join("x")).unwrap();
        fs::write(s.join("x/a"), "A").unwrap();
        fs::set_permissions(&s, fs::Permissions::from_mode(0o555)).unwrap();
        let _g = Unlock(s.clone());
        if fs::create_dir(s.join("probe")).is_ok() {
            return; // root
        }
        let r = move_items(&[s.join("x")], &d, &mut Ctl::new(ConflictAction::Overwrite));
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!((r.copied, r.partial), (0, 1));
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.removed_dirs.is_empty());
        assert!(s.join("x").is_dir());
        assert_eq!(fs::read_to_string(d.join("x/a")).unwrap(), "A");
    }

    // ---- round-4 review fixes ----

    /// Removes the first entry it finds inside `p`, then fails (partial cleanup).
    fn partial_remove(p: &Path) -> io::Result<()> {
        if let Some(e) = fs::read_dir(p)?.next() {
            remove_source(&e?.path())?;
        }
        Err(io::Error::other("injected"))
    }

    fn big_tree(s: &Path) {
        fs::create_dir(s.join("x")).unwrap();
        for n in ["a", "b", "c"] {
            fs::write(s.join("x").join(n), n).unwrap();
        }
    }

    fn assert_each_file_somewhere(s: &Path, d: &Path) {
        for n in ["a", "b", "c"] {
            let got = fs::read_to_string(d.join("x").join(n)).unwrap();
            assert_eq!(got, n);
        }
        assert!(!names(d).iter().any(|n| n.starts_with(".hdir")));
        let _ = s;
    }

    #[test]
    fn exdev_dir_move_partial_source_cleanup_keeps_complete_dest() {
        let (_t, s, d) = two_dirs();
        big_tree(&s);
        let r = move_items_with_remove(&[s.join("x")], &d, &mut ctl(), &exdev_err, &partial_remove);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_each_file_somewhere(&s, &d);
        assert_eq!((r.copied, r.partial), (0, 1));
        assert!(r.warnings.iter().any(
            |w| w.contains("원본 일부 정리 실패") && w.contains(s.join("x").to_str().unwrap())
        ));
        // Source keeps whatever was not removed; no undo pair (source not restorable).
        assert!(r.moved.is_empty());
        assert_eq!(fs::read_dir(s.join("x")).unwrap().count(), 2);
    }

    #[test]
    fn exdev_dir_over_file_partial_cleanup_keeps_dest_and_drops_backup() {
        let (_t, s, d) = dir_over_file_setup();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = move_items_with_remove(&[s.join("x")], &d, &mut c, &exdev_err, &partial_remove);
        assert_eq!(fs::read_to_string(d.join("x/f")).unwrap(), "inner");
        assert_eq!(names(&d), vec!["x"]);
        assert_eq!((r.copied, r.partial, r.overwritten), (0, 1, 1));
    }

    /// Runs `f` on the n-th `is_cancelled` poll (1-based).
    struct PollHook {
        n: usize,
        polls: std::cell::Cell<usize>,
        f: std::cell::RefCell<Option<Box<dyn FnOnce()>>>,
        action: ConflictAction,
        conflicts: Vec<PathBuf>,
    }
    impl PollHook {
        fn new(n: usize, action: ConflictAction, f: impl FnOnce() + 'static) -> Self {
            PollHook {
                n,
                polls: 0.into(),
                f: std::cell::RefCell::new(Some(Box::new(f))),
                action,
                conflicts: vec![],
            }
        }
    }
    impl OpControl for PollHook {
        fn on_progress(&mut self, _: u64, _: &Path) {}
        fn is_cancelled(&self) -> bool {
            self.polls.set(self.polls.get() + 1);
            if self.polls.get() == self.n
                && let Some(f) = self.f.borrow_mut().take()
            {
                f();
            }
            false
        }
        fn on_conflict(&mut self, d: &Path) -> ConflictAction {
            self.conflicts.push(d.to_path_buf());
            self.action
        }
    }

    /// Poll order: copy_loop's copy_entry (1), then copy_dir's pre-create check (2).
    fn dir_race_setup(
        action: ConflictAction,
        file_intruder: bool,
    ) -> (tempfile::TempDir, PathBuf, PathBuf, PollHook) {
        let (t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::write(s.join("x/new"), "NEW").unwrap();
        let dc = d.join("x");
        let h = PollHook::new(2, action, move || {
            if file_intruder {
                fs::write(&dc, "INTRUDER").unwrap();
            } else {
                fs::create_dir(&dc).unwrap();
                fs::write(dc.join("keep"), "KEEP").unwrap();
            }
        });
        (t, s, d, h)
    }

    #[test]
    fn dir_appearing_before_create_asks_and_skip_keeps_intruder() {
        let (_t, s, d, mut h) = dir_race_setup(ConflictAction::Skip, false);
        let r = copy_items(&[s.join("x")], &d, &mut h);
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(h.conflicts, vec![d.join("x")]);
        assert_eq!(fs::read_to_string(d.join("x/keep")).unwrap(), "KEEP");
        assert!(!d.join("x/new").exists());
        assert_eq!((r.skipped, r.copied), (1, 0));
        assert_eq!(names(&d), vec!["x"]);
    }

    #[test]
    fn dir_appearing_before_create_overwrite_merges_and_cancel_stops() {
        let (_t, s, d, mut h) = dir_race_setup(ConflictAction::Overwrite, false);
        let r = copy_items(&[s.join("x")], &d, &mut h);
        assert_eq!(h.conflicts, vec![d.join("x")]);
        assert_eq!(r.copied, 1);
        assert_eq!(fs::read_to_string(d.join("x/keep")).unwrap(), "KEEP");
        assert_eq!(fs::read_to_string(d.join("x/new")).unwrap(), "NEW");

        let (_t, s, d, mut h) = dir_race_setup(ConflictAction::Cancel, true);
        let r = copy_items(&[s.join("x")], &d, &mut h);
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert_eq!(fs::read_to_string(d.join("x")).unwrap(), "INTRUDER");
        assert_eq!(names(&d), vec!["x"]);
    }

    /// What came while the copy ran is told as what was there before.
    #[test]
    fn what_came_meanwhile_and_was_replaced_or_joined_is_told() {
        let (_t, s, d) = two_dirs();
        for name in ["a b", "한's"] {
            fs::write(s.join(name), "NEW").unwrap();
        }
        let sources = [s.join("a b"), s.join("한's")];
        let late = d.join("a b");
        let mut h = Hook::new(ConflictAction::Overwrite, move || {
            fs::write(&late, "ANOTHER'S").unwrap();
        });
        let r = copy_items(&sources, &d, &mut h);
        assert_eq!((r.copied, r.overwritten), (2, 1));
        assert_eq!(r.tops.replaced, sources[..1]);

        // a folder that came: its items went into it
        let (_t, s, d, mut h) = dir_race_setup(ConflictAction::Overwrite, false);
        let r = copy_items(&[s.join("x")], &d, &mut h);
        assert_eq!(r.copied, 1);
        assert_eq!(r.tops.merged, [s.join("x")]);

        // a file that came where the folder goes
        let (_t, s, d, mut h) = dir_race_setup(ConflictAction::Overwrite, true);
        let r = copy_items(&[s.join("x")], &d, &mut h);
        assert_eq!((r.copied, r.overwritten), (1, 1));
        assert_eq!(r.tops.replaced, [s.join("x")]);

        // a file that came inside a new folder and was replaced there
        let (_t, s, d) = two_dirs();
        fs::create_dir(s.join("x")).unwrap();
        fs::write(s.join("x/f"), "NEW").unwrap();
        let late = d.join("x").join("f");
        let mut h = Hook::new(ConflictAction::Overwrite, move || {
            fs::write(&late, "ANOTHER'S").unwrap();
        });
        let r = copy_items(&[s.join("x")], &d, &mut h);
        assert_eq!((r.copied, r.overwritten), (1, 1));
        assert_eq!(r.tops.replaced, [s.join("x")]);
    }

    /// The same of a move to another disk, where only one of two met a file.
    #[test]
    fn a_move_tells_just_the_item_that_replaced_what_came_meanwhile() {
        let (_t, s, d) = two_dirs();
        for name in ["a", "b"] {
            fs::write(s.join(name), "NEW").unwrap();
        }
        let sources = [s.join("a"), s.join("b")];
        let late = d.join("b");
        let polls = std::cell::Cell::new(0);
        // `b` comes when its own copy is under way
        struct Late<'a>(&'a std::cell::Cell<usize>, PathBuf);
        impl OpControl for Late<'_> {
            fn on_progress(&mut self, _: u64, at: &Path) {
                if at.ends_with("b") && self.0.replace(1) == 0 {
                    fs::write(&self.1, "ANOTHER'S").unwrap();
                }
            }
            fn is_cancelled(&self) -> bool {
                false
            }
            fn on_conflict(&mut self, _: &Path) -> ConflictAction {
                ConflictAction::Overwrite
            }
        }
        let mut h = Late(&polls, late);
        let r = move_items_with(&sources, &d, &mut h, &exdev_err);
        assert_eq!((r.copied, r.overwritten, polls.get()), (2, 1, 1), "{r:?}");
        assert_eq!(r.tops.replaced, sources[1..]);
    }

    #[test]
    fn restore_backup_keeps_both_when_dest_is_not_ours() {
        let (_t, _s, d) = two_dirs();
        let (b, dest) = (d.join(".hdir-bak-x"), d.join("x"));
        fs::write(&b, "ORIGINAL").unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("keep"), "KEEP").unwrap();
        let mut acc = Acc::default();
        let e = restore_backup(&b, &dest, &mut acc).unwrap_err();
        assert!(e.to_string().contains(b.to_str().unwrap()), "{e}");
        assert_eq!(fs::read_to_string(&b).unwrap(), "ORIGINAL");
        assert_eq!(fs::read_to_string(dest.join("keep")).unwrap(), "KEEP");

        // A dest this operation created is discarded and the original returns.
        fs::remove_dir_all(&dest).unwrap();
        fs::create_dir(&dest).unwrap();
        acc.created.push(dest.clone());
        restore_backup(&b, &dest, &mut acc).unwrap();
        assert_eq!(fs::read_to_string(&dest).unwrap(), "ORIGINAL");
    }

    #[test]
    fn move_dir_over_file_intruder_dir_is_kept_with_backup() {
        let (_t, s, d) = dir_over_file_setup();
        let dc = d.join("x");
        // Polls: move_entry (1), copy_entry (2), copy_dir (3) -> then create_dir.
        // The original file is parked by now; an intruder takes its name.
        let mut h = PollHook::new(3, ConflictAction::Skip, move || {
            // x is parked, so the name is free
            fs::create_dir(&dc).unwrap();
            fs::write(dc.join("keep"), "KEEP").unwrap();
        });
        // First conflict (file at d/x) is answered Skip too, so use Overwrite first.
        struct Seq<'a>(&'a mut PollHook, Vec<ConflictAction>);
        impl OpControl for Seq<'_> {
            fn on_progress(&mut self, _: u64, _: &Path) {}
            fn is_cancelled(&self) -> bool {
                self.0.is_cancelled()
            }
            fn on_conflict(&mut self, d: &Path) -> ConflictAction {
                self.0.conflicts.push(d.to_path_buf());
                self.1.remove(0)
            }
        }
        let mut c = Seq(
            &mut h,
            vec![ConflictAction::Overwrite, ConflictAction::Skip],
        );
        let r = move_items_with(&[s.join("x")], &d, &mut c, &exdev_err);
        let e = failed(r);
        assert!(e.contains(".hdir-bak"), "{e}");
        assert_eq!(fs::read_to_string(d.join("x/keep")).unwrap(), "KEEP");
        assert!(!d.join("x/f").exists());
        let bak: Vec<_> = names(&d)
            .into_iter()
            .filter(|n| n.starts_with(".hdir-bak"))
            .collect();
        assert_eq!(bak.len(), 1);
        assert_eq!(fs::read_to_string(d.join(&bak[0])).unwrap(), "ORIGINAL");
        assert_eq!(fs::read_to_string(s.join("x/f")).unwrap(), "inner");
    }

    #[cfg(unix)]
    #[test]
    fn copy_file_helper_never_follows_a_swapped_symlink() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("secret"), "SECRET").unwrap();
        std::os::unix::fs::symlink(s.join("secret"), s.join("link")).unwrap();
        let mut acc = Acc::default();
        let step =
            super::copy_file(&s.join("link"), &d.join("out"), &mut ctl(), &mut acc, false).unwrap();
        assert_eq!(step, Step::Skipped);
        assert_eq!(acc.skipped, 1);
        assert_eq!(acc.warnings.len(), 1, "{:?}", acc.warnings);
        assert!(names(&d).is_empty());

        // A directory swapped in is not a regular file either.
        fs::create_dir(s.join("dir")).unwrap();
        let step =
            super::copy_file(&s.join("dir"), &d.join("out2"), &mut ctl(), &mut acc, false).unwrap();
        assert_eq!(step, Step::Skipped);
        assert!(names(&d).is_empty());

        // A regular file still copies, with its own permissions.
        fs::set_permissions(s.join("secret"), fs::Permissions::from_mode(0o640)).unwrap();
        let step = super::copy_file(
            &s.join("secret"),
            &d.join("ok"),
            &mut ctl(),
            &mut acc,
            false,
        )
        .unwrap();
        assert_eq!(step, Step::Done);
        let m = fs::metadata(d.join("ok")).unwrap().permissions().mode() & 0o777;
        assert_eq!(m, 0o640);
    }

    fn os_unsupported(_: &Path, _: &Path) -> io::Result<()> {
        Err(crate::platform::test_unsupported())
    }

    #[test]
    fn noreplace_fallback_links_regular_files_and_never_clobbers() {
        let (_t, s, d) = two_dirs();
        let link = |a: &Path, b: &Path| fs::hard_link(a, b);
        fs::write(s.join("f"), "NEW").unwrap();
        rename_noreplace_with(&s.join("f"), &d.join("f"), &os_unsupported, &link, None).unwrap();
        assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "NEW");
        assert!(!s.join("f").exists());

        fs::write(s.join("g"), "NEW2").unwrap();
        fs::write(d.join("g"), "OLD").unwrap();
        let e = rename_noreplace_with(&s.join("g"), &d.join("g"), &os_unsupported, &link, None)
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(d.join("g")).unwrap(), "OLD");
        assert_eq!(fs::read_to_string(s.join("g")).unwrap(), "NEW2");
    }

    #[test]
    fn noreplace_fallback_refuses_dirs_and_failed_links() {
        let (_t, s, d) = two_dirs();
        let link = |a: &Path, b: &Path| fs::hard_link(a, b);
        fs::create_dir(s.join("x")).unwrap();
        let e = rename_noreplace_with(&s.join("x"), &d.join("x"), &os_unsupported, &link, None)
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
        assert!(s.join("x").is_dir() && !d.join("x").exists());

        fs::write(s.join("f"), "F").unwrap();
        for code in crate::platform::test_link_failures() {
            let bad = move |_: &Path, _: &Path| Err(io::Error::from_raw_os_error(code));
            let e = rename_noreplace_with(&s.join("f"), &d.join("f"), &os_unsupported, &bad, None)
                .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::Unsupported, "{code}");
            assert_eq!(fs::read_to_string(s.join("f")).unwrap(), "F");
            assert!(!d.join("f").exists());
        }
    }

    /// No atomic rename and no hard links: macOS on exFAT.
    #[cfg(unix)]
    fn noreplace_bare(from: &Path, to: &Path, reserve: RenameFn) -> io::Result<()> {
        let link = |_: &Path, _: &Path| Err(crate::platform::test_unsupported());
        rename_noreplace_with(from, to, &os_unsupported, &link, Some(reserve))
    }

    #[cfg(unix)]
    #[test]
    fn noreplace_by_reserving_the_name_never_replaces_anything() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("f 한"), "NEW").unwrap();
        fs::create_dir(s.join("dir")).unwrap();
        fs::write(s.join("dir/in"), "in").unwrap();
        for n in ["f 한", "dir"] {
            noreplace_bare(&s.join(n), &d.join(n), &reserve_and_rename).unwrap();
            assert!(!s.join(n).exists(), "{n}");
        }
        assert_eq!(fs::read_to_string(d.join("f 한")).unwrap(), "NEW");
        assert_eq!(fs::read_to_string(d.join("dir/in")).unwrap(), "in");

        // taken by a file, an empty file, a full and an empty folder
        fs::write(s.join("f"), "MINE").unwrap();
        fs::create_dir(s.join("g")).unwrap();
        fs::write(s.join("g/in"), "MINE").unwrap();
        fs::write(d.join("file"), "OLD").unwrap();
        fs::write(d.join("empty file"), "").unwrap();
        fs::create_dir_all(d.join("full/x")).unwrap();
        fs::create_dir(d.join("empty")).unwrap();
        for from in ["f", "g"] {
            for to in ["file", "empty file", "full", "empty"] {
                let e = noreplace_bare(&s.join(from), &d.join(to), &reserve_and_rename);
                let kind = e.unwrap_err().kind();
                assert_eq!(kind, io::ErrorKind::AlreadyExists, "{from} -> {to}");
            }
        }
        assert_eq!(fs::read_to_string(s.join("f")).unwrap(), "MINE");
        assert_eq!(fs::read_to_string(s.join("g/in")).unwrap(), "MINE");
        assert_eq!(fs::read_to_string(d.join("file")).unwrap(), "OLD");
        assert!(d.join("full/x").is_dir() && d.join("empty").is_dir());
        assert_eq!(fs::read_dir(d.join("empty")).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn noreplace_leaves_a_name_another_program_wrote_to_meanwhile() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("f"), "MINE").unwrap();
        fs::create_dir(s.join("g")).unwrap();
        fs::write(s.join("g/in"), "MINE").unwrap();
        for (from, theirs) in [("f", "f"), ("g", "g/theirs")] {
            let reserve = |a: &Path, b: &Path| {
                reserve_and_rename_with(a, b, &|| {
                    fs::write(d.join(theirs), "THEIRS").unwrap();
                })
            };
            let e = noreplace_bare(&s.join(from), &d.join(from), &reserve).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{from}");
            assert_eq!(fs::read_to_string(d.join(theirs)).unwrap(), "THEIRS");
        }
        assert_eq!(fs::read_to_string(s.join("f")).unwrap(), "MINE");
        assert_eq!(fs::read_to_string(s.join("g/in")).unwrap(), "MINE");
    }

    #[cfg(unix)]
    #[test]
    fn noreplace_takes_its_reservation_back_when_the_rename_fails() {
        let (_t, s, d) = two_dirs();
        for n in ["f", "g"] {
            if n == "f" {
                fs::write(s.join(n), "MINE").unwrap();
            } else {
                fs::create_dir(s.join(n)).unwrap();
            }
            let gone = || {
                let _ = fs::rename(s.join(n), s.join("elsewhere"));
            };
            let reserve = |a: &Path, b: &Path| reserve_and_rename_with(a, b, &gone);
            let e = noreplace_bare(&s.join(n), &d.join(n), &reserve).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::NotFound, "{n}");
            assert!(!exists(&d.join(n)), "{n}");
            let _ = fs::remove_file(s.join("elsewhere"));
        }
    }

    #[test]
    fn report_done_sources_lists_only_fully_processed_items() {
        let (_t, s, d) = two_dirs();
        fs::write(s.join("a"), "A").unwrap();
        fs::write(s.join("b"), "B").unwrap();
        fs::write(d.join("b"), "OLD").unwrap();
        let mut c = Ctl::new(ConflictAction::Skip);
        let r = copy_items(&[s.join("a"), s.join("b")], &d, &mut c);
        assert_eq!((r.copied, r.skipped), (1, 1));
        assert_eq!(r.done_sources, vec![s.join("a")]);

        fs::remove_file(d.join("a")).unwrap();
        let mut c = Ctl::new(ConflictAction::Skip);
        let r = move_items(&[s.join("a"), s.join("b")], &d, &mut c);
        assert_eq!(r.done_sources, vec![s.join("a")]);
    }

    #[test]
    fn accepted_names_are_exactly_one_normal_component() {
        for n in ["a", "한글 파일", "x.tar.gz", ".hidden", "a b", "it's"] {
            validate_name(n).unwrap_or_else(|e| panic!("{n}: {e}"));
            let c: Vec<_> = Path::new(n).components().collect();
            assert!(
                matches!(c.as_slice(), [std::path::Component::Normal(_)]),
                "{n}: {c:?}"
            );
        }
        for n in ["", ".", "..", "a/b", "/", "a/", "../x"] {
            assert!(validate_name(n).is_err(), "{n:?}");
        }
    }

    #[test]
    fn windows_name_rules_reject_unusable_names() {
        for n in [
            "C:foo",
            "file:stream",
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\u{1}b",
            "a\tb",
            "trail.",
            "trail ",
            "CON",
            "con",
            "PRN",
            "Aux",
            "NUL",
            "nul.txt",
            "COM1",
            "com9.x",
            "LPT1",
            "lpt9.tar.gz",
            "NUL .txt",
            "com¹",
            "LPT³.md",
            "conin$",
            "CONOUT$",
        ] {
            assert!(!windows_name_ok(n), "{n:?} must be rejected");
        }
        for n in [
            "a", "한글", ".hidden", "console", "COM0", "COM10", "LPT", "COM12", "com¹¹", "nul2",
            "x.nul", "a b", "file.txt",
        ] {
            assert!(windows_name_ok(n), "{n:?} must be accepted");
        }
    }

    // ---- Windows (HDIR-65) ----

    #[cfg(windows)]
    #[allow(clippy::permissions_set_readonly_false)] // Windows-only readonly attribute
    mod windows {
        use super::*;
        use crate::platform::test_exdev;

        #[test]
        fn readonly_attribute_is_copied_to_files() {
            let (_t, s, d) = two_dirs();
            let f = s.join("ro.txt");
            fs::write(&f, "data").unwrap();
            let mut p = fs::metadata(&f).unwrap().permissions();
            p.set_readonly(true);
            fs::set_permissions(&f, p).unwrap();
            let r = copy_items(std::slice::from_ref(&f), &d, &mut ctl());
            assert_eq!(r.outcome, OpOutcome::Done);
            assert!(
                fs::metadata(d.join("ro.txt"))
                    .unwrap()
                    .permissions()
                    .readonly()
            );
            assert_eq!(names(&d), vec!["ro.txt"], "no temp leftovers");
            // let the tempdir clean up
            for p in [f, d.join("ro.txt")] {
                let mut perm = fs::metadata(&p).unwrap().permissions();
                perm.set_readonly(false);
                fs::set_permissions(&p, perm).unwrap();
            }
        }

        #[test]
        fn overwrite_replaces_a_readonly_destination() {
            let (_t, s, d) = two_dirs();
            fs::write(s.join("f"), "NEW").unwrap();
            fs::write(d.join("f"), "OLD").unwrap();
            let mut perm = fs::metadata(d.join("f")).unwrap().permissions();
            perm.set_readonly(true);
            fs::set_permissions(d.join("f"), perm).unwrap();
            let mut c = Ctl::new(ConflictAction::Overwrite);
            let r = copy_items(&[s.join("f")], &d, &mut c);
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "NEW");
        }

        #[test]
        fn rename_noreplace_is_atomic_and_never_replaces_files() {
            let (_t, s, d) = two_dirs();
            fs::write(s.join("f"), "NEW").unwrap();
            fs::write(d.join("f"), "OLD").unwrap();
            let e = rename_noreplace(&s.join("f"), &d.join("f")).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "OLD");
            assert_eq!(fs::read_to_string(s.join("f")).unwrap(), "NEW");
            rename_noreplace(&s.join("f"), &d.join("g")).unwrap();
            assert_eq!(fs::read_to_string(d.join("g")).unwrap(), "NEW");
        }

        #[test]
        fn rename_noreplace_moves_dirs_and_refuses_existing_targets() {
            let (_t, s, d) = two_dirs();
            fs::create_dir(s.join("x")).unwrap();
            fs::write(s.join("x/in"), "i").unwrap();
            rename_noreplace(&s.join("x"), &d.join("x")).unwrap();
            assert_eq!(fs::read_to_string(d.join("x/in")).unwrap(), "i");
            fs::create_dir(s.join("x")).unwrap();
            let e = rename_noreplace(&s.join("x"), &d.join("x")).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
            assert!(s.join("x").is_dir());
        }

        #[test]
        fn rename_replace_overwrites_an_existing_file() {
            let (_t, s, d) = two_dirs();
            fs::write(s.join("f"), "NEW").unwrap();
            fs::write(d.join("f"), "OLD").unwrap();
            rename_replace(&s.join("f"), &d.join("f")).unwrap();
            assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "NEW");
            assert!(!s.join("f").exists());
        }

        #[test]
        fn not_same_device_error_takes_the_cross_device_fallback() {
            // ERROR_NOT_SAME_DEVICE (17) injected as the move's rename error.
            assert!(is_cross_device(&test_exdev()));
            assert!(!is_cross_device(&io::Error::from_raw_os_error(18)));
            let (_t, s, d) = two_dirs();
            fs::write(s.join("f"), "F").unwrap();
            let r = move_items_with(&[s.join("f")], &d, &mut ctl(), &|_: &Path, _: &Path| {
                Err(test_exdev())
            });
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            assert_eq!(fs::read_to_string(d.join("f")).unwrap(), "F");
            assert!(!s.join("f").exists());
        }

        #[test]
        fn backslash_is_not_a_file_name() {
            assert!(validate_name("a\\b").is_err());
            assert!(validate_name("ab").is_ok());
        }

        #[test]
        fn unusable_names_are_rejected_with_the_message() {
            for n in ["C:foo", "f:stream", "nul", "NUL.txt", "a?", "t.", "t "] {
                let e = validate_name(n).unwrap_err();
                assert!(e.to_string().contains("사용할 수 없는 이름"), "{n}: {e}");
            }
            assert!(make_dir(Path::new("."), "C:foo").is_err());
        }

        #[test]
        fn privilege_error_skips_a_symlink_with_a_warning() {
            // Link reading and creation are both injected: no privilege needed.
            let (_t, s, d) = two_dirs();
            let read = |_: &Path| Ok(PathBuf::from("t"));
            let denied = |_: &Path, _: &Path, _: &Path| Err(io::Error::from_raw_os_error(1314));
            let mut acc = Acc::default();
            let step = copy_symlink_with(
                &s.join("l"),
                &d.join("l"),
                &mut ctl(),
                &mut acc,
                false,
                &read,
                &denied,
            )
            .unwrap();
            assert_eq!(step, Step::Skipped);
            assert_eq!(acc.skipped, 1);
            assert!(
                acc.warnings[0].contains("symlink 생성 권한 없음 (개발자 모드 필요)"),
                "{:?}",
                acc.warnings
            );
            assert!(names(&d).is_empty());
        }

        #[test]
        fn other_creation_errors_are_not_swallowed() {
            let (_t, s, d) = two_dirs();
            let read = |_: &Path| Ok(PathBuf::from("t"));
            let broken = |_: &Path, _: &Path, _: &Path| Err(io::Error::from_raw_os_error(5));
            let r = copy_symlink_with(
                &s.join("l"),
                &d.join("l"),
                &mut ctl(),
                &mut Acc::default(),
                false,
                &read,
                &broken,
            );
            assert!(r.is_err());
        }

        /// Build a symlink fixture. `None` only for the privilege error (1314);
        /// any other failure is a real failure.
        fn try_link(
            make: impl Fn(&Path, &Path) -> io::Result<()>,
            target: &str,
            link: &Path,
        ) -> Option<()> {
            match make(Path::new(target), link) {
                Ok(()) => Some(()),
                Err(e) if is_symlink_privilege_error(&e) => {
                    eprintln!("symlink privilege missing (1314): fixture skipped");
                    None
                }
                Err(e) => panic!("symlink fixture failed: {e}"),
            }
        }

        #[test]
        fn file_dir_and_broken_dir_symlinks_are_copied_as_the_right_kind() {
            use std::os::windows::fs::{FileTypeExt, symlink_dir, symlink_file};
            let (_t, s, d) = two_dirs();
            fs::write(s.join("t"), "x").unwrap();
            fs::create_dir(s.join("td")).unwrap();
            fs::create_dir(s.join("gone")).unwrap();
            if try_link(|t, l| symlink_file(t, l), "t", &s.join("lf")).is_none() {
                return;
            }
            try_link(|t, l| symlink_dir(t, l), "td", &s.join("ld")).unwrap();
            try_link(|t, l| symlink_dir(t, l), "gone", &s.join("bd")).unwrap();
            fs::remove_dir(s.join("gone")).unwrap(); // now a broken dir link
            assert!(
                fs::symlink_metadata(s.join("bd"))
                    .unwrap()
                    .file_type()
                    .is_symlink_dir()
            );
            let r = copy_items(&[s.join("lf"), s.join("ld"), s.join("bd")], &d, &mut ctl());
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            for (n, dir, target) in [("lf", false, "t"), ("ld", true, "td"), ("bd", true, "gone")] {
                let ft = fs::symlink_metadata(d.join(n)).unwrap().file_type();
                assert!(ft.is_symlink(), "{n}");
                assert_eq!(ft.is_symlink_dir(), dir, "{n} kind");
                assert_eq!(ft.is_symlink_file(), !dir, "{n} kind");
                assert_eq!(fs::read_link(d.join(n)).unwrap(), Path::new(target));
            }
        }

        #[test]
        fn removing_dir_and_file_symlinks_works() {
            use std::os::windows::fs::{symlink_dir, symlink_file};
            let (_t, s, _d) = two_dirs();
            fs::write(s.join("t"), "x").unwrap();
            fs::create_dir(s.join("td")).unwrap();
            fs::write(s.join("td/in"), "keep").unwrap();
            if try_link(|t, l| symlink_file(t, l), "t", &s.join("lf")).is_none() {
                return;
            }
            try_link(|t, l| symlink_dir(t, l), "td", &s.join("ld")).unwrap();
            remove_source(&s.join("ld")).unwrap();
            remove_source(&s.join("lf")).unwrap();
            assert!(!exists(&s.join("ld")) && !exists(&s.join("lf")));
            assert_eq!(fs::read_to_string(s.join("td/in")).unwrap(), "keep");
            assert!(s.join("t").exists());
        }

        #[test]
        fn source_symlink_is_not_opened_as_a_file() {
            use std::os::windows::fs::symlink_file;
            let (_t, s, _d) = two_dirs();
            fs::write(s.join("t"), "x").unwrap();
            if symlink_file("t", s.join("l")).is_err() {
                return;
            }
            assert!(open_source(&s.join("l")).unwrap().is_none());
            assert!(open_source(&s.join("t")).unwrap().is_some());
            assert!(
                open_source(&s).unwrap().is_none(),
                "directories are not files"
            );
        }

        #[test]
        fn same_file_ignores_case_and_rejects_other_files() {
            let (_t, s, _d) = two_dirs();
            fs::write(s.join("Abc.txt"), "x").unwrap();
            fs::write(s.join("other.txt"), "x").unwrap();
            assert!(same_file(&s.join("Abc.txt"), &s.join("aBC.TXT")));
            assert!(!same_file(&s.join("Abc.txt"), &s.join("other.txt")));
            assert!(!same_file(&s.join("Abc.txt"), &s.join("missing")));
        }

        #[test]
        fn temp_name_is_capped_by_characters() {
            let long = "한".repeat(300);
            let t = temp_sibling(Path::new(&format!("C:\\x\\{long}")));
            let n = t.file_name().unwrap().to_string_lossy().into_owned();
            assert!(n.chars().count() < 160, "{}", n.chars().count());
        }
    }

    // ---- HDIR-202: nested names Win32 would read as another item ----

    mod alias_202 {
        use super::*;
        use crate::testutil::{AliasDir, NESTED};

        /// The sources and destinations are plain paths, as a panel makes
        /// them: only the names inside the folder need the exact spelling.
        fn setup() -> AliasDir {
            let d = AliasDir::new();
            d.nested("sub");
            d.dir("dest");
            d
        }

        #[test]
        fn alias202_copy_of_a_folder_keeps_every_nested_item_apart() {
            let d = setup();
            let r = copy_items(&[d.root().join("sub")], &d.root().join("dest"), &mut ctl());
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            d.assert_nested("dest/sub");
            d.assert_nested("sub");
        }

        #[test]
        fn alias202_move_renames_the_folder_whole() {
            let d = setup();
            let r = move_items(&[d.root().join("sub")], &d.root().join("dest"), &mut ctl());
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            d.assert_nested("dest/sub");
            assert!(!d.exists("sub"));
        }

        #[test]
        fn alias202_move_by_copy_then_delete_removes_exactly_the_source() {
            let d = setup();
            let r = move_items_with(
                &[d.root().join("sub")],
                &d.root().join("dest"),
                &mut ctl(),
                &|_, _| Err(crate::platform::test_exdev()),
            );
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            d.assert_nested("dest/sub");
            assert!(!d.exists("sub"), "the source is gone");
        }

        #[test]
        fn alias202_move_merging_into_an_existing_folder() {
            let d = setup();
            d.nested("dest/sub");
            for (rel, _) in NESTED {
                d.file(&format!("dest/sub/{rel}"), &format!("old {rel}"));
            }
            let r = move_items(
                &[d.root().join("sub")],
                &d.root().join("dest"),
                &mut Ctl::new(ConflictAction::Overwrite),
            );
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            d.assert_nested("dest/sub");
            assert!(!d.exists("sub"));
        }

        #[test]
        fn alias202_copy_over_an_existing_folder_overwrites_item_by_item() {
            let d = setup();
            d.nested("dest/sub");
            for (rel, _) in NESTED {
                d.file(&format!("dest/sub/{rel}"), &format!("old {rel}"));
            }
            let r = copy_items(
                &[d.root().join("sub")],
                &d.root().join("dest"),
                &mut Ctl::new(ConflictAction::Overwrite),
            );
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            d.assert_nested("dest/sub");
            d.assert_nested("sub");
        }

        #[test]
        fn alias202_size_scan_counts_each_item_once_with_its_own_size() {
            let d = setup();
            let t = measure(&[d.root().join("sub")]).unwrap();
            let bytes: u64 = NESTED.iter().map(|(_, s)| s.len() as u64).sum();
            assert_eq!((t.files, t.bytes), (4, bytes));
        }

        #[test]
        fn alias202_undo_of_a_move_puts_each_item_back() {
            use crate::undo::{UndoOp, UndoStack};
            for by_copy in [false, true] {
                let d = setup();
                let r = if by_copy {
                    move_items_with(
                        &[d.root().join("sub")],
                        &d.root().join("dest"),
                        &mut ctl(),
                        &|_, _| Err(crate::platform::test_exdev()),
                    )
                } else {
                    move_items(&[d.root().join("sub")], &d.root().join("dest"), &mut ctl())
                };
                assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
                let back = UndoStack::apply(UndoOp::Move {
                    pairs: r.moved,
                    removed_dirs: r.removed_dirs,
                    marks: r.marks,
                });
                assert!(back.message.is_ok(), "{back:?}");
                d.assert_nested("sub");
                assert!(!d.exists("dest/sub"), "by_copy {by_copy}");
            }
        }

        #[test]
        fn alias202_a_top_level_dot_folder_moved_by_copy_leaves_its_neighbour() {
            let d = AliasDir::look_alikes();
            d.dir("dest");
            let r = move_items_with(
                &[d.at("foo.")],
                &d.root().join("dest"),
                &mut ctl(),
                &|_, _| Err(crate::platform::test_exdev()),
            );
            assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
            assert_eq!(d.read("dest/foo./in_dot").as_deref(), Some("in_dot"));
            assert!(!d.exists("dest/foo"), "never the look-alike");
            assert!(!d.exists("foo."), "the source is gone");
            assert_eq!(d.read("foo/in_foo").as_deref(), Some("in_foo"));
            assert_eq!(d.read("foo /in_space").as_deref(), Some("in_space"));
        }
    }

    // ---- HDIR-296: a move knows what it moved ----

    /// `x` and the folder `k` go into `d`, which has a `k` to merge with.
    fn moved_with_marks(root: &Path, by_copy: bool) -> OpReport {
        let (s, d) = (root.join("s"), root.join("d"));
        fs::create_dir_all(s.join("k/sub")).unwrap();
        fs::create_dir_all(d.join("k")).unwrap();
        for f in ["x", "k/in", "k/sub/deep"] {
            fs::write(s.join(f), f).unwrap();
        }
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let items = [s.join("x"), s.join("k")];
        let r = match by_copy {
            true => move_items_with(&items, &d, &mut c, &|_, _| {
                Err(crate::platform::test_exdev())
            }),
            false => move_items(&items, &d, &mut c),
        };
        assert_eq!(r.outcome, OpOutcome::Done, "{r:?}");
        r
    }

    #[test]
    fn a_move_notes_each_item_where_it_arrived() {
        for by_copy in [false, true] {
            let t = tempdir().unwrap();
            let r = moved_with_marks(t.path(), by_copy);
            let mut known = crate::mark::Marks::default();
            for (_, to) in &r.moved {
                known.note(to);
            }
            assert_eq!(r.moved.len(), 3);
            assert_ne!(known, Default::default());
            assert_eq!(r.marks, known, "by copy: {by_copy}");
        }
    }

    #[test]
    fn a_move_is_undone_also_when_it_was_a_copy_and_the_files_were_used() {
        use crate::undo::{UndoOp, UndoStack};
        for by_copy in [false, true] {
            let t = tempdir().unwrap();
            let r = moved_with_marks(t.path(), by_copy);
            fs::write(t.path().join("d/x"), "edited in place").unwrap();
            fs::write(t.path().join("d/k/sub/new"), "new").unwrap();
            let back = UndoStack::apply(UndoOp::Move {
                pairs: r.moved,
                removed_dirs: r.removed_dirs,
                marks: r.marks,
            });
            assert!(back.message.is_ok(), "{by_copy}: {back:?}");
            let x = fs::read_to_string(t.path().join("s/x")).unwrap();
            assert_eq!(x, "edited in place");
            assert!(t.path().join("s/k/sub/new").exists());
        }
    }

    /// Between two real drives: nothing made up about the copy.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_move_to_another_drive_is_undone() {
        use crate::undo::{UndoOp, UndoStack};
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &Path| fs::metadata(p).unwrap().dev();
        let there = tempfile::tempdir_in("/dev/shm").unwrap();
        // (the temporary folder may be in memory too)
        let places = [std::env::temp_dir(), env!("CARGO_MANIFEST_DIR").into()];
        let here = places
            .iter()
            .filter_map(|p| tempfile::tempdir_in(p).ok())
            .find(|d| dev(d.path()) != dev(there.path()))
            .expect("two drives");
        let (s, d) = (here.path(), there.path());
        fs::create_dir(s.join("k")).unwrap();
        fs::write(s.join("k/in"), "in").unwrap();
        fs::write(s.join("x"), "x").unwrap();
        let mut c = Ctl::new(ConflictAction::Overwrite);
        let r = move_items(&[s.join("x"), s.join("k")], d, &mut c);
        assert_eq!((&r.outcome, r.moved.len()), (&OpOutcome::Done, 2), "{r:?}");
        assert!(!r.marks.other_at(&d.join("x")) && !r.marks.other_at(&d.join("k")));
        fs::write(d.join("k/new"), "new").unwrap();
        // another file takes the place of the first
        fs::rename(d.join("x"), d.join("kept")).unwrap();
        fs::write(d.join("x"), "another file").unwrap();
        let back = UndoStack::apply(UndoOp::Move {
            pairs: r.moved,
            removed_dirs: r.removed_dirs,
            marks: r.marks,
        });
        assert!(back.message.unwrap_err().ends_with(": x"));
        // (`k` is a copy again: an older undo must not take it for another)
        assert_eq!(back.anew, [s.join("k")]);
        assert!(s.join("k/in").exists() && s.join("k/new").exists());
        assert!(!s.join("x").exists() && !d.join("k").exists());
    }

    /// A failure inside a folder says where in it.
    #[cfg(unix)]
    #[test]
    fn a_copy_or_move_that_fails_inside_a_folder_names_the_item() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: no arguments, cannot fail
        if unsafe { libc::geteuid() == 0 } {
            return;
        }
        struct Back(PathBuf);
        impl Drop for Back {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o644));
            }
        }
        struct Go;
        impl OpControl for Go {
            fn on_conflict(&mut self, _: &Path) -> ConflictAction {
                ConflictAction::Overwrite
            }
            fn on_progress(&mut self, _: u64, _: &Path) {}
            fn is_cancelled(&self) -> bool {
                false
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (src, dst) = (t.path().join("s"), t.path().join("d"));
        fs::create_dir_all(src.join("project/sub dir")).unwrap();
        fs::create_dir(&dst).unwrap();
        let file = src.join("project/sub dir/한 '1'");
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o0)).unwrap();
        let _back = Back(file);
        let cross: RenameFn = &|_, _| Err(io::Error::from(io::ErrorKind::CrossesDevices));
        for r in [
            copy_items(&[src.join("project")], &dst, &mut Go),
            move_items_with(&[src.join("project")], &dst, &mut Go, cross),
        ] {
            let OpOutcome::Failed(why) = &r.outcome else {
                panic!("{:?}", r.outcome);
            };
            assert!(why.starts_with("project/sub dir/한 '1': "), "{why}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_that_skips_a_special_file_names_it() {
        use std::os::unix::ffi::OsStrExt;
        struct Go;
        impl OpControl for Go {
            fn on_conflict(&mut self, _: &Path) -> ConflictAction {
                ConflictAction::Overwrite
            }
            fn on_progress(&mut self, _: u64, _: &Path) {}
            fn is_cancelled(&self) -> bool {
                false
            }
        }
        let t = tempfile::tempdir().unwrap();
        let (src, dst) = (t.path().join("s"), t.path().join("d"));
        fs::create_dir_all(src.join("p q")).unwrap();
        fs::create_dir(&dst).unwrap();
        let pipe = src.join("p q/한 '1'");
        let c = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: a valid path that outlives the call
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let r = copy_items(&[src.join("p q")], &dst, &mut Go);
        assert_eq!(r.partial, 1);
        assert_eq!(r.unfinished, vec!["p q/한 '1': 특수 파일이라 건너뜀"]);
    }

    /// A skip line names what was being copied, also when the question only
    /// came up as the copy was put in place.
    #[test]
    fn a_skip_decided_at_the_last_step_names_the_source() {
        struct Late(PathBuf, Vec<(Mark, PathBuf)>);
        impl OpControl for Late {
            fn on_progress(&mut self, _: u64, _: &Path) {
                fs::write(&self.0, "came meanwhile").unwrap();
            }
            fn on_line(&mut self, mark: Mark, path: &Path) {
                self.1.push((mark, path.to_path_buf()));
            }
            fn is_cancelled(&self) -> bool {
                false
            }
            fn on_conflict(&mut self, _: &Path) -> ConflictAction {
                ConflictAction::Skip
            }
        }
        let (_t, s, d) = two_dirs();
        fs::write(s.join("a b.txt"), "new").unwrap();
        let mut late = Late(d.join("a b.txt"), Vec::new());
        copy_items(&[s.join("a b.txt")], &d, &mut late);
        assert_eq!(late.1, [(Mark::Skipped, s.join("a b.txt"))]);
    }
}

#[cfg(test)]
#[path = "fs_ops_flush_tests.rs"]
pub(crate) mod flush_tests;
