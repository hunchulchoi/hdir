//! Undo stack for reversible file operations (no terminal IO).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::mark::Marks;
use crate::remote_ops;
use crate::session::{RemoteSession, disconnected_msg};
use crate::trash::{TrashBackend, TrashEntry, TrashedItem};
use ::trash::TrashItem;

const CAP: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoOp {
    Mkdir {
        path: PathBuf,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
        marks: Marks,
    },
    /// `(original, new)` pairs.
    Move {
        pairs: Vec<(PathBuf, PathBuf)>,
        /// Emptied source directories that were removed by a merge.
        removed_dirs: Vec<PathBuf>,
        marks: Marks,
    },
    /// A multi-rename (Ctrl+R) in one folder: `(old, new)` names. Undo is one
    /// step, so swaps and cycles come back too.
    BatchRename {
        dir: PathBuf,
        pairs: Vec<(String, String)>,
        marks: Marks,
    },
    /// The same for the files of a list, in many folders below `root`. Undo is
    /// one step as well.
    BatchRenameIn {
        root: PathBuf,
        groups: Vec<crate::rename::Group>,
        marks: Marks,
    },
    /// An empty file made with Shift+F7; undo removes it only while empty.
    NewFile {
        path: PathBuf,
    },
    /// The same on a remote host.
    RemoteNewFile {
        session: Arc<RemoteSession>,
        path: PathBuf,
    },
    /// A folder created on a remote host; undo runs `rmdir` there.
    RemoteMkdir {
        session: Arc<RemoteSession>,
        path: PathBuf,
    },
    /// A rename on a remote host; undo moves it back without clobbering.
    RemoteRename {
        session: Arc<RemoteSession>,
        from: PathBuf,
        to: PathBuf,
    },
    /// Items sent to the trash; undo restores them to their original paths.
    Trash {
        /// The exact entries F8 created (id + original path + time).
        items: Vec<TrashedItem>,
    },
    /// Items deleted for good (Shift+F8). Nothing to reverse: undoing it only
    /// says so, which also keeps the press from undoing an older operation the
    /// user did not mean.
    PermanentDelete {
        count: usize,
        /// Folders whose removal began and failed: part of them is gone.
        partial: usize,
    },
}

impl UndoOp {
    /// The server that this was done on.
    pub fn server(&self) -> Option<&Arc<RemoteSession>> {
        match self {
            UndoOp::RemoteNewFile { session, .. }
            | UndoOp::RemoteMkdir { session, .. }
            | UndoOp::RemoteRename { session, .. } => Some(session),
            _ => None,
        }
    }

    /// The folders and files that reversing this takes away from where they
    /// are now, and the host they are on (`None`: this computer).
    pub fn takes_away(&self) -> (Option<&str>, Vec<PathBuf>) {
        match self {
            UndoOp::Mkdir { path } | UndoOp::NewFile { path } => (None, vec![path.clone()]),
            UndoOp::Rename { to, .. } => (None, vec![to.clone()]),
            UndoOp::Move { pairs, .. } => (None, pairs.iter().map(|(_, to)| to.clone()).collect()),
            UndoOp::BatchRename { dir, pairs, .. } => {
                (None, pairs.iter().map(|(_, to)| dir.join(to)).collect())
            }
            UndoOp::BatchRenameIn { groups, .. } => {
                let new = groups.iter().flat_map(|g| g.paths().map(|(_, to)| to));
                (None, new.collect())
            }
            UndoOp::RemoteNewFile { session, path } | UndoOp::RemoteMkdir { session, path } => {
                (Some(&session.name), vec![path.clone()])
            }
            UndoOp::RemoteRename { session, to, .. } => (Some(&session.name), vec![to.clone()]),
            UndoOp::Trash { .. } | UndoOp::PermanentDelete { .. } => (None, Vec::new()),
        }
    }
}

impl UndoOp {
    /// Does reversing this put something back at `was`, or below it?
    pub fn puts_back(&self, was: &Path) -> bool {
        let under = |p: &Path| p.starts_with(was);
        match self {
            UndoOp::Move { pairs, .. } => pairs.iter().any(|(old, _)| under(old)),
            UndoOp::Trash { items } => items.iter().any(|i| under(&i.path)),
            UndoOp::Rename { from, .. } => under(from),
            UndoOp::Mkdir { path } | UndoOp::NewFile { path } => under(path),
            UndoOp::BatchRename { dir, pairs, .. } => {
                pairs.iter().any(|(old, _)| under(&dir.join(old)))
            }
            UndoOp::BatchRenameIn { groups, .. } => {
                groups.iter().any(|g| g.paths().any(|(old, _)| under(&old)))
            }
            _ => false,
        }
    }

    /// Forget what would be put back at one of `was` or below: it is back.
    /// `false`: nothing is left to do.
    fn forget(&mut self, was: &[PathBuf]) -> bool {
        let gone = |p: &Path| was.iter().any(|w| p.starts_with(w));
        match self {
            UndoOp::Move {
                pairs,
                removed_dirs,
                ..
            } => {
                pairs.retain(|(old, _)| !gone(old));
                removed_dirs.retain(|d| !gone(d));
                !pairs.is_empty() || !removed_dirs.is_empty()
            }
            UndoOp::Trash { items } => {
                items.retain(|i| !gone(&i.path));
                !items.is_empty()
            }
            UndoOp::Rename { from, .. } => !gone(from),
            UndoOp::Mkdir { path } | UndoOp::NewFile { path } => !gone(path),
            UndoOp::BatchRename { dir, pairs, .. } => {
                pairs.retain(|(old, _)| !gone(&dir.join(old)));
                !pairs.is_empty()
            }
            UndoOp::BatchRenameIn { groups, .. } => {
                for g in groups.iter_mut() {
                    let dir = g.dir.clone();
                    g.pairs.retain(|(old, _)| !gone(&dir.join(old)));
                }
                groups.retain(|g| !g.pairs.is_empty());
                !groups.is_empty()
            }
            _ => true,
        }
    }
}

#[derive(Debug)]
pub struct UndoStack {
    ops: Vec<UndoOp>,
    /// For each op, the id of its record in the journal, if it has one.
    ids: Vec<Option<String>>,
    /// Records of which an undo gave something up: what is left of them
    /// cannot make them whole.
    short: HashSet<String>,
    cap: usize,
}

impl Default for UndoStack {
    fn default() -> Self {
        Self {
            ops: Vec::new(),
            cap: CAP,
            ids: Vec::new(),
            short: HashSet::new(),
        }
    }
}

impl UndoStack {
    pub fn push(&mut self, op: UndoOp) {
        self.push_with_id(op, None);
    }

    /// [`Self::push`] with the id of the journal's record of `op`.
    pub fn push_with_id(&mut self, op: UndoOp, id: Option<String>) {
        self.ops.push(op);
        self.ids.push(id);
        if self.ops.len() > self.cap {
            self.ops.remove(0);
            self.ids.remove(0);
        }
    }

    /// The journal's record of the latest op.
    pub fn last_id(&self) -> Option<&str> {
        self.ids.last()?.as_deref()
    }

    pub fn len(&self) -> usize {
        self.ops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }

    /// hdir itself made what is at `paths` anew (or below them). The older
    /// entries must not take that for another file: they look at it again.
    /// Blocking.
    pub fn made_anew(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let mut paths: HashSet<PathBuf> = paths.iter().cloned().collect();
        // An entry knows its files by the folder names of its time: going
        // back, the paths get the names from before each entry. The entries
        // seen so far say where such a file is now.
        let mut newer: Vec<HashMap<Cow<Path>, Cow<Path>>> = Vec::new();
        for op in self.ops.iter_mut().rev() {
            let (marks, pairs): (_, Pairs) = match op {
                UndoOp::Rename { from, to, marks } => {
                    (marks, vec![((&*from).into(), (&*to).into())])
                }
                UndoOp::Move { pairs, marks, .. } => {
                    let pairs = pairs.iter().map(|(old, new)| (old.into(), new.into()));
                    (marks, pairs.collect())
                }
                UndoOp::BatchRename { dir, pairs, marks } => (marks, exact(dir, pairs)),
                UndoOp::BatchRenameIn { groups, marks, .. } => {
                    let all = groups.iter().flat_map(|g| exact(&g.dir, &g.pairs));
                    (marks, all.collect())
                }
                _ => continue,
            };
            marks.look_again(&paths, |p| {
                let there = newer.iter().rev();
                there.fold(p.to_path_buf(), renamed)
            });
            paths = names_before(paths, &pairs);
            newer.push(pairs.into_iter().collect());
        }
    }

    /// The latest op.
    pub fn last(&self) -> Option<&UndoOp> {
        self.ops.last()
    }

    /// Remove and return the latest op without touching the filesystem.
    pub fn pop(&mut self) -> Option<UndoOp> {
        self.pop_with_id().map(|(op, _)| op)
    }

    /// [`Self::pop`] with the id of the journal's record.
    pub fn pop_with_id(&mut self) -> Option<(UndoOp, Option<String>)> {
        let op = self.ops.pop()?;
        Some((op, self.ids.pop().flatten()))
    }

    /// Take out the op whose record in the journal is `id`: it was undone
    /// from there.
    pub fn take_id(&mut self, id: &str) -> Option<UndoOp> {
        let at = self.ids.iter().position(|i| i.as_deref() == Some(id))?;
        self.ids.remove(at);
        Some(self.ops.remove(at))
    }

    /// The op of the record `id`, and whether Ctrl+Z reaches it next.
    pub fn of_id(&self, id: &str) -> Option<(&UndoOp, bool)> {
        let at = self.ids.iter().position(|i| i.as_deref() == Some(id))?;
        Some((&self.ops[at], at + 1 == self.ops.len()))
    }

    /// What is at `was` of the record `id` is back: Ctrl+Z is not to try it.
    pub fn forget_returned(&mut self, id: &str, was: &[PathBuf]) {
        let Some(at) = self.ids.iter().position(|i| i.as_deref() == Some(id)) else {
            return;
        };
        if !self.ops[at].forget(was) {
            self.ids.remove(at);
            self.ops.remove(at);
        }
    }

    /// Put `op` where the one of the record `id` was.
    pub fn replace_id(&mut self, id: &str, op: UndoOp) {
        if let Some(at) = self.ids.iter().position(|i| i.as_deref() == Some(id)) {
            self.ops[at] = op;
        }
    }

    pub fn mark_short(&mut self, id: &str) {
        self.short.insert(id.to_string());
    }

    pub fn is_short(&self, id: &str) -> bool {
        self.short.contains(id)
    }

    /// Take the `newer` entries on top.
    pub fn extend(&mut self, newer: UndoStack) {
        self.short.extend(newer.short);
        for (op, id) in newer.ops.into_iter().zip(newer.ids) {
            self.push_with_id(op, id);
        }
    }

    /// Pop and reverse the latest op. The op is consumed, even on error, except
    /// that failed parts of a move are pushed back for a retry. Existing files
    /// are never overwritten.
    pub fn undo(&mut self) -> Result<String, String> {
        let op = self
            .pop()
            .ok_or_else(|| crate::i18n::t("되돌릴 작업 없음", "Nothing to undo"))?;
        let UndoApplied {
            message,
            retry,
            anew,
            ..
        } = Self::apply(op);
        self.made_anew(&anew);
        if let Some(r) = retry {
            self.push(r);
        }
        message
    }

    /// Reverse `op` on the filesystem without touching any stack (usable from a
    /// worker thread). `retry` holds what failed and may be pushed back.
    pub fn apply(op: UndoOp) -> UndoApplied {
        match op {
            UndoOp::Trash { .. } => Self::apply_with_store(op, &*crate::trash::system_store()),
            op => apply_with(
                op,
                &|d| fs::create_dir_all(d),
                None,
                &crate::fs_ops::recase,
                &crate::fs_ops::move_path_no_overwrite,
            ),
        }
    }

    /// Like [`apply`](Self::apply) with an explicit trash backend.
    pub fn apply_with_store(op: UndoOp, store: &dyn TrashBackend) -> UndoApplied {
        apply_with(
            op,
            &|d| fs::create_dir_all(d),
            Some(store),
            &crate::fs_ops::recase,
            &crate::fs_ops::move_path_no_overwrite,
        )
    }
}

/// [`UndoStack::apply`] with another [`crate::fs_ops::recase`], for the app's
/// tests of an undo that stops half way.
#[cfg(test)]
pub(crate) fn apply_with_recase(op: UndoOp, recase: Recase) -> UndoApplied {
    let create_dir = |d: &Path| fs::create_dir_all(d);
    let move_back = &crate::fs_ops::move_path_no_overwrite;
    apply_with(op, &create_dir, None, recase, move_back)
}

/// `(old, new)` paths of an entry.
type Pairs<'a> = Vec<(Cow<'a, Path>, Cow<'a, Path>)>;

/// The `(old, new)` names in `dir` as paths, spelled as the marks have them.
fn exact(dir: &Path, pairs: &[(String, String)]) -> Pairs<'static> {
    let path = |n: &String| crate::platform::join_exact(dir, OsStr::new(n)).into();
    let pairs = pairs.iter().map(|(old, new)| (path(old), path(new)));
    pairs.collect()
}

/// `path` with the new name of the nearest folder (or itself) in `names`.
fn renamed(path: PathBuf, names: &HashMap<Cow<Path>, Cow<Path>>) -> PathBuf {
    match path.ancestors().find_map(|a| Some((a, names.get(a)?))) {
        // (joining an empty rest would add a separator)
        Some((from, to)) => match path.strip_prefix(from) {
            Ok(rest) if !rest.as_os_str().is_empty() => to.join(rest),
            _ => to.to_path_buf(),
        },
        None => path,
    }
}

/// Where `paths` (and all below them) are once the `(old, new)` `pairs` are
/// undone.
fn names_before(paths: HashSet<PathBuf>, pairs: &Pairs) -> HashSet<PathBuf> {
    // moved out of one of the paths by the undo: on its own from then on
    let mut before: HashSet<PathBuf> = pairs
        .iter()
        .filter(|(_, new)| new.ancestors().any(|a| paths.contains(a)))
        .map(|(old, _)| old.to_path_buf())
        .collect();
    let back = pairs.iter().map(|(old, new)| (new.clone(), old.clone()));
    let olds: HashMap<Cow<Path>, Cow<Path>> = back.collect();
    before.extend(paths.into_iter().map(|p| renamed(p, &olds)));
    before
}

/// Why the undo of the new folder `path` did not remove it.
fn mkdir_kept(path: &Path, e: &std::io::Error) -> String {
    // with a cause of its own, it is one that could not be read
    if e.kind() == std::io::ErrorKind::DirectoryNotEmpty && e.get_ref().is_none() {
        let name = base(path);
        return crate::tr!(
            "되돌릴 수 없음: {name}에 내용이 있어 지우지 않음",
            "Cannot undo: {name} is not empty, so it was not removed"
        );
    }
    crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}")
}

/// Outcome of [`UndoStack::apply`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoApplied {
    pub message: Result<String, String>,
    /// Remaining work after a partial failure, to push back for a retry.
    pub retry: Option<UndoOp>,
    /// Files left under another name that could not be put back:
    /// `(name now, original name)`. The app shows them in a dialog.
    pub stranded: Vec<(String, String)>,
    /// Files of a batch rename that are back, and files any undo left under a
    /// third name: `(from, to)` paths. A list of found files follows them.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// What is at these paths was made anew by the undo (a folder created
    /// again, a copy from another drive), see [`UndoStack::made_anew`].
    pub anew: Vec<PathBuf>,
    /// `(from, to)` of each item of a move that went back, for what names
    /// folders by path (the favorites).
    pub back: Vec<(PathBuf, PathBuf)>,
}

fn apply_with(
    op: UndoOp,
    create_dir: &dyn Fn(&Path) -> std::io::Result<()>,
    store: Option<&dyn TrashBackend>,
    recase: Recase,
    move_back: MoveBack,
) -> UndoApplied {
    let done = |message| UndoApplied {
        stranded: Vec::new(),
        anew: Vec::new(),
        moved: Vec::new(),
        back: Vec::new(),
        message,
        retry: None,
    };
    match op {
        UndoOp::Mkdir { path } => done(
            crate::platform::remove_empty_dir(&path)
                .map(|()| {
                    crate::tr!(
                        "되돌림: 폴더 생성 취소 {}",
                        "Undone: created folder {}",
                        base(&path)
                    )
                })
                .map_err(|e| mkdir_kept(&path, &e)),
        ),
        UndoOp::NewFile { path } => {
            // the check and the removal are two steps: another program that
            // writes the file in between loses what it wrote. Accepted: the
            // file was made here moments ago, and Ctrl+Z is the user's own.
            let empty = fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() == 0);
            let res = if empty {
                fs::remove_file(&path).map_err(|e| e.to_string())
            } else {
                Err(remote_ops::not_empty_msg())
            };
            done(
                res.map(|()| new_file_undone(&path))
                    .map_err(|e| crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}")),
            )
        }
        UndoOp::RemoteNewFile { session, path } => {
            let res = remote_ops::rm_empty(&session, &path);
            remote_undo(res, new_file_undone(&path), || UndoOp::RemoteNewFile {
                session: Arc::clone(&session),
                path: path.clone(),
            })
        }
        UndoOp::BatchRename { dir, pairs, marks } => undo_batch_rename(dir, pairs, &marks),
        UndoOp::BatchRenameIn {
            root,
            groups,
            marks,
        } => {
            let fold = crate::rename::Rules::default().fold_case;
            undo_groups_with(&root, groups, &marks, &|d, ps| {
                crate::rename::apply(d, ps, fold)
            })
        }
        // Nothing to reverse. This press is spent on saying so; the next one
        // reaches whatever was done before.
        // a `sudo` delete that did not take everything: no number is known
        UndoOp::PermanentDelete {
            count: 0,
            partial: 0,
        } => done(Err(crate::tr!(
            "영구 삭제는 되돌릴 수 없음 (한 번 더 누르면 그 앞의 작업을 되돌림)",
            "a permanent delete cannot be undone (press again to undo the operation before)"
        ))),
        UndoOp::PermanentDelete { count, partial } if partial > 0 => done(Err(crate::tr!(
            "영구 삭제 {count}개와 일부만 지워진 폴더 {partial}개는 되돌릴 수 없음 (한 번 더 누르면 그 앞의 작업을 되돌림)",
            "{count} permanently deleted items and {partial} partly deleted folders cannot be undone (press again to undo the operation before)"
        ))),
        UndoOp::PermanentDelete { count, .. } => done(Err(crate::tr!(
            "영구 삭제 {count}개는 되돌릴 수 없음 (한 번 더 누르면 그 앞의 작업을 되돌림)",
            "{count} permanently deleted items cannot be undone (press again to undo the operation before)"
        ))),
        UndoOp::RemoteMkdir { session, path } => {
            let res = remote_ops::rmdir(&session, &path);
            remote_undo(
                res,
                crate::tr!(
                    "되돌림: 폴더 생성 취소 {}",
                    "Undone: created folder {}",
                    base(&path)
                ),
                || UndoOp::RemoteMkdir {
                    session: Arc::clone(&session),
                    path: path.clone(),
                },
            )
        }
        UndoOp::RemoteRename { session, from, to } => {
            let res = remote_ops::rename(&session, &to, &base(&from)).map(|_| ());
            let ok_msg = crate::tr!(
                "되돌림: 이름 변경 {} → {}",
                "Undone: rename {} → {}",
                base(&to),
                base(&from)
            );
            remote_undo(res, ok_msg, || UndoOp::RemoteRename {
                session: Arc::clone(&session),
                from: from.clone(),
                to: to.clone(),
            })
        }
        UndoOp::Rename { to, marks, .. } if marks.other_at(&to) => done(Err(format!(
            "{}{}",
            nothing_to_undo(),
            not_the_same(&[base(&to)])
        ))),
        UndoOp::Rename {
            from,
            to,
            mut marks,
        } => {
            let mut anew = Vec::new();
            match restore_with(&to, &from, &mut anew, recase, move_back) {
                Ok(()) => UndoApplied {
                    anew,
                    ..done(Ok(crate::tr!(
                        "되돌림: 이름 변경 {} → {}",
                        "Undone: rename {} → {}",
                        base(&to),
                        base(&from)
                    )))
                },
                // under neither name: the next undo starts from where it is
                Err(Restore::Stranded(message, at)) => {
                    marks.forget(&to);
                    marks.note(&at);
                    UndoApplied {
                        stranded: vec![(base(&at), base(&from))],
                        moved: vec![(to, at.clone())],
                        retry: Some(UndoOp::Rename {
                            from,
                            to: at,
                            marks,
                        }),
                        anew,
                        ..done(Err(message))
                    }
                }
                Err(e) => UndoApplied {
                    anew,
                    ..done(Err(e.into_msg()))
                },
            }
        }
        UndoOp::Move {
            pairs,
            removed_dirs,
            mut marks,
        } => {
            if !pairs.is_empty() && pairs.iter().all(|(_, new)| marks.other_at(new)) {
                let names: Vec<String> = pairs.iter().map(|(_, new)| base(new)).collect();
                return done(and_other(Err(nothing_to_undo().to_string()), &names));
            }
            let mut anew = Vec::new();
            let total = pairs.len() + removed_dirs.len();
            let mut errors = Vec::new();
            let mut failed_dirs = Vec::new();
            let mut failed_pairs = Vec::new();
            let mut back = Vec::new();
            // new names that another file has by now
            let mut other = Vec::new();
            let mut stranded = Vec::new();
            let mut moved = Vec::new();
            // Merged-away source directories first, so they exist again.
            for dir in removed_dirs {
                anew.extend(first_missing(&dir));
                if let Err(e) = create_dir(&dir) {
                    errors.push(crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}"));
                    failed_dirs.push(dir);
                }
            }
            for (orig, new) in pairs {
                if marks.other_at(&new) {
                    other.push(base(&new));
                    continue;
                }
                match restore_with(&new, &orig, &mut anew, recase, move_back) {
                    Ok(()) => back.push((new, orig)),
                    Err(Restore::Stranded(e, at)) => {
                        errors.push(e);
                        marks.forget(&new);
                        marks.note(&at);
                        stranded.push((base(&at), base(&orig)));
                        moved.push((new, at.clone()));
                        failed_pairs.push((orig, at));
                    }
                    Err(Restore::Failed(e)) => {
                        errors.push(e);
                        failed_pairs.push((orig, new));
                    }
                    // Restored but the old place is not clean: a retry would
                    // only say "already exists", so do not keep the pair for
                    // a retry. It is back all the same: favorites follow.
                    Err(Restore::Dirty(e)) => {
                        errors.push(e);
                        back.push((new, orig));
                    }
                }
            }
            let total = total - other.len();
            let message = if !errors.is_empty() {
                let ok = total.saturating_sub(errors.len());
                Err(crate::tr!(
                    "되돌림 일부 실패 ({ok}/{total}): {}",
                    "Undo partly failed ({ok}/{total}): {}",
                    errors[0]
                ))
            } else {
                Ok(crate::tr!(
                    "되돌림: 이동 {total}개",
                    "Undone: move of {total}"
                ))
            };
            // Keep only what failed so the user can retry.
            let retry =
                (!failed_pairs.is_empty() || !failed_dirs.is_empty()).then_some(UndoOp::Move {
                    pairs: failed_pairs,
                    removed_dirs: failed_dirs,
                    marks,
                });
            UndoApplied {
                stranded,
                anew,
                moved,
                back,
                message: and_other(message, &other),
                retry,
            }
        }
        UndoOp::Trash { items } => {
            let Some(store) = store else {
                return done(Err(crate::i18n::t(
                    "휴지통을 사용할 수 없음",
                    "Trash unavailable",
                )
                .into()));
            };
            undo_trash(store, items)
        }
    }
}

/// Undo a multi-rename: put back every name that can be and skip the ones
/// whose renamed file is gone. What still cannot be put back (a name taken
/// meanwhile) is reported by name and the entry is consumed, like a failed
/// remote undo: a name that stays taken must never keep the older entries
/// from being undone.
fn undo_batch_rename(
    dir: PathBuf,
    pairs: Vec<(String, String)>,
    marks: &crate::mark::Marks,
) -> UndoApplied {
    let fold = crate::rename::Rules::default().fold_case;
    undo_batch_rename_with(dir, pairs, marks, &|d, ps| {
        crate::rename::apply(d, ps, fold)
    })
}

use crate::rename::ApplyFn;

fn undo_batch_rename_with(
    dir: PathBuf,
    pairs: Vec<(String, String)>,
    marks: &Marks,
    run: ApplyFn,
) -> UndoApplied {
    batch_undone(put_batch_back(&dir, pairs, marks, run))
}

/// Every folder by itself: what cannot be put back in one does not keep the
/// others from it.
fn undo_groups_with(
    root: &Path,
    groups: Vec<crate::rename::Group>,
    marks: &Marks,
    run: ApplyFn,
) -> UndoApplied {
    let mut sum = BatchBack::default();
    for g in groups {
        let b = put_batch_back(&g.dir, g.pairs, marks, run);
        let shown = |n: &String| crate::rename::shown(root, &g.dir, n);
        sum.all += b.all;
        sum.skipped += b.skipped;
        sum.failed.extend(b.failed.iter().map(shown));
        sum.other.extend(b.other.iter().map(shown));
        let told = |e: String| crate::rename::in_folder(root, &g.dir, &e);
        sum.first_err = sum.first_err.or(b.first_err.map(told));
        sum.stuck = sum.stuck.or(b.stuck.map(told));
        let left = b.stranded.iter().map(|(n, w)| (shown(n), shown(w)));
        sum.stranded.extend(left);
        sum.back += b.back;
        sum.moved.extend(b.moved);
    }
    batch_undone(sum)
}

/// What came of putting a batch back.
#[derive(Default)]
struct BatchBack {
    /// The renamed files that were still there, and those that were not.
    all: usize,
    skipped: usize,
    /// Names (from before) that could not be put back, or were not tried.
    failed: Vec<String>,
    /// New names that another file has by now: it is left alone.
    other: Vec<String>,
    first_err: Option<String>,
    /// Files were left under another name: why.
    stuck: Option<String>,
    stranded: Vec<(String, String)>,
    /// How many are back.
    back: usize,
    /// `(from, to)` of the files that are back, or under a third name.
    moved: Vec<(PathBuf, PathBuf)>,
}

fn put_batch_back(
    dir: &Path,
    pairs: Vec<(String, String)>,
    marks: &Marks,
    run: ApplyFn,
) -> BatchBack {
    let total = pairs.len();
    // (old, new) of the renamed files that are still there
    let here: Vec<(String, String)> = pairs
        .into_iter()
        .filter(|(_, new)| {
            crate::platform::join_exact(dir, std::ffi::OsStr::new(new))
                .symlink_metadata()
                .is_ok()
        })
        .collect();
    let skipped = total - here.len();
    // the name is there, but is it the renamed file?
    let (other, here): (Vec<_>, Vec<_>) = here
        .into_iter()
        .partition(|(_, new)| marks.other_at(&crate::platform::join_exact(dir, OsStr::new(new))));
    let mut out = BatchBack {
        all: here.len(),
        skipped,
        other: other.into_iter().map(|(_, new)| new).collect(),
        ..BatchBack::default()
    };
    // as (name now, name before)
    let back: Vec<(String, String)> = here.into_iter().map(|(o, n)| (n, o)).collect();
    if back.is_empty() {
        return out;
    }
    let Err(e) = run(dir, &back) else {
        out.are_back(dir, &back);
        return out;
    };
    if !e.rolled_back {
        out.stopped(dir, &back, e);
        return out;
    }
    out.first_err = Some(e.message);
    // everything was put back: try them one by one
    for (n, pair) in back.iter().enumerate() {
        let one = std::slice::from_ref(pair);
        match run(dir, one) {
            Ok(()) => out.are_back(dir, one),
            Err(e) if e.rolled_back => out.failed.push(pair.1.clone()),
            Err(e) => {
                // nothing more is safe here: the rest is not tried
                out.stopped(dir, one, e);
                let rest = back[n + 1..].iter().map(|(_, old)| old.clone());
                out.failed.extend(rest);
                break;
            }
        }
    }
    out
}

impl BatchBack {
    /// `(name now, name before)` of files in `dir` that have their old name.
    fn are_back(&mut self, dir: &Path, pairs: &[(String, String)]) {
        self.back += pairs.len();
        let paths = pairs.iter().map(|(n, o)| (dir.join(n), dir.join(o)));
        self.moved.extend(paths);
    }

    /// Putting `pairs` back stopped half way, and what was done could not be
    /// taken back: each file is where the steps that stayed left it.
    fn stopped(&mut self, dir: &Path, pairs: &[(String, String)], e: crate::rename::BatchError) {
        for pair in pairs {
            let left = crate::rename::still_moved(vec![pair.clone()], &e.stranded);
            match left.into_iter().next() {
                None => self.are_back(dir, std::slice::from_ref(pair)),
                Some(at) => {
                    if at.0 != pair.0 {
                        self.moved.push((dir.join(&pair.0), dir.join(&at.0)));
                    }
                    self.stranded.push(at);
                }
            }
        }
        self.stuck = Some(e.cause);
    }
}

fn nothing_to_undo() -> &'static str {
    crate::i18n::t("되돌릴 것이 없음", "Nothing to undo")
}

/// Added to a message: `names` do not have the file that got them (as far as
/// can be told, see [`crate::mark`]), so they are as they were.
fn not_the_same(names: &[String]) -> String {
    let names = names.join(", ");
    crate::tr!(
        " · 다른 파일이거나 바뀐 파일이라 그대로 둠: {names}",
        " · left alone, another file or a changed one: {names}"
    )
}

/// Never a plain success when files were left alone: they are not back.
fn and_other(message: Result<String, String>, other: &[String]) -> Result<String, String> {
    if other.is_empty() {
        return message;
    }
    let (Ok(msg) | Err(msg)) = message;
    Err(msg + &not_the_same(other))
}

/// What to say about it.
fn batch_undone(b: BatchBack) -> UndoApplied {
    let (all, skipped) = (b.all, b.skipped);
    let message = if let Some(cause) = &b.stuck {
        let mut msg = crate::tr!("되돌릴 수 없음: {cause}", "Cannot undo: {cause}");
        if !b.failed.is_empty() {
            let names = b.failed.join(", ");
            msg.push_str(&crate::tr!(" · 안 됨: {names}", " · not undone: {names}"));
        }
        if b.back > 0 {
            let n = b.back;
            msg.push_str(&crate::tr!(" · {n}개는 되돌림", " · {n} put back"));
        }
        Err(msg)
    } else if all == 0 && !b.other.is_empty() {
        let mut msg = nothing_to_undo().to_string();
        if skipped > 0 {
            msg.push_str(&crate::tr!(
                " (사라진 {skipped}개 건너뜀)",
                " ({skipped} gone, skipped)"
            ));
        }
        Err(msg)
    } else if all == 0 {
        // nothing to put back: not a success
        Err(crate::tr!(
            "되돌릴 것이 없음: 바뀐 파일 {skipped}개가 모두 사라짐",
            "Nothing to undo: all {skipped} renamed files are gone"
        ))
    } else if b.failed.is_empty() {
        let mut msg = crate::tr!(
            "되돌림: 이름 일괄 변경 {all}개",
            "Undone: batch rename of {all}"
        );
        if skipped > 0 {
            msg.push_str(&crate::tr!(
                " (사라진 {skipped}개 건너뜀)",
                " ({skipped} gone, skipped)"
            ));
        }
        Ok(msg)
    } else {
        let ok = all - b.failed.len();
        let mut msg = crate::tr!(
            "되돌림 일부 실패 ({ok}/{all}): {}",
            "Undo partly failed ({ok}/{all}): {}",
            b.failed.join(", ")
        );
        if let Some(e) = b.first_err {
            msg.push_str(&format!(" · {e}"));
        }
        Err(msg)
    };
    let message = and_other(message, &b.other);
    UndoApplied {
        message,
        retry: None,
        stranded: b.stranded,
        moved: b.moved,
        anew: Vec::new(),
        back: Vec::new(),
    }
}

fn new_file_undone(path: &Path) -> String {
    crate::tr!(
        "되돌림: 파일 생성 취소 {}",
        "Undone: created file {}",
        base(path)
    )
}

/// Result of a remote undo. A dropped connection keeps the op for a retry;
/// any other failure consumes it (the remote state is unknown).
fn remote_undo(
    res: Result<(), String>,
    ok_msg: String,
    again: impl FnOnce() -> UndoOp,
) -> UndoApplied {
    match res {
        Ok(()) => UndoApplied {
            stranded: Vec::new(),
            anew: Vec::new(),
            moved: Vec::new(),
            back: Vec::new(),
            message: Ok(ok_msg),
            retry: None,
        },
        Err(e) => UndoApplied {
            stranded: Vec::new(),
            anew: Vec::new(),
            moved: Vec::new(),
            back: Vec::new(),
            retry: (e == disconnected_msg()).then(again),
            message: Err(crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}")),
        },
    }
}

/// Undo an F8 through the OS trash. With an in-app view the exact entries
/// F8 created are found again (id, original path and time must all match) and
/// restored, never overwriting; otherwise the OS file manager is opened and
/// the op is consumed. Whatever could not be restored stays for a retry.
fn undo_trash(store: &dyn TrashBackend, items: Vec<TrashedItem>) -> UndoApplied {
    if !store.supports_view() {
        return UndoApplied {
            stranded: Vec::new(),
            anew: Vec::new(),
            moved: Vec::new(),
            back: Vec::new(),
            message: store.open_os_trash().map(|()| {
                crate::i18n::t(
                    "Finder 휴지통에서 '되돌려 놓기'로 복원하세요",
                    "Use 'Put Back' in the Finder trash to restore",
                )
                .to_string()
            }),
            retry: None,
        };
    }
    let list = match store.list_items() {
        Ok(l) => l,
        Err(e) => {
            return UndoApplied {
                stranded: Vec::new(),
                anew: Vec::new(),
                moved: Vec::new(),
                back: Vec::new(),
                message: Err(crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}")),
                retry: Some(UndoOp::Trash { items }),
            };
        }
    };
    let by_id: HashMap<&OsStr, &TrashItem> = list.iter().map(|i| (i.id.as_os_str(), i)).collect();
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for it in items {
        match by_id.get(it.id.as_os_str()) {
            Some(i) if i.original_path() == it.path && i.time_deleted == it.time_deleted => {
                found.push((TrashEntry::new((*i).clone(), None, false), it));
            }
            _ => missing.push(it),
        }
    }
    let mut parts = Vec::new();
    let mut retry_items = Vec::new();
    let mut anew = Vec::new();
    let mut problem = !missing.is_empty();
    if !found.is_empty() {
        let entries: Vec<TrashEntry> = found.iter().map(|(e, _)| e.clone()).collect();
        let res = store.restore(&entries);
        anew.clone_from(&res.restored);
        if res.collisions.is_empty() && res.errors.is_empty() {
            parts.push(crate::tr!(
                "되돌림: 휴지통 복원 {}개",
                "Undone: restored {} from trash",
                res.restored.len()
            ));
        } else {
            problem = true;
            parts.push(crate::tr!(
                "되돌림 일부 실패: {}",
                "Undo partly failed: {}",
                res.summary()
            ));
            // Everything not restored (collision, error, refusal) stays.
            retry_items.extend(
                found
                    .into_iter()
                    .filter(|(_, it)| !res.restored.contains(&it.path))
                    .map(|(_, it)| it),
            );
        }
    }
    if !missing.is_empty() {
        parts.push(crate::tr!(
            "일부 항목을 휴지통에서 찾지 못함: {}개",
            "Some items not found in trash: {}",
            missing.len()
        ));
        retry_items.extend(missing);
    }
    let message = parts.join(" · ");
    UndoApplied {
        stranded: Vec::new(),
        anew,
        moved: Vec::new(),
        back: Vec::new(),
        message: if problem { Err(message) } else { Ok(message) },
        retry: (!retry_items.is_empty()).then_some(UndoOp::Trash { items: retry_items }),
    }
}

fn base(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.to_string_lossy().into_owned())
}

enum Restore {
    Failed(String),
    /// Copied back, but the old location could not be fully removed.
    Dirty(String),
    /// A change of case only stopped half way: the file has this temporary
    /// name now.
    Stranded(String, PathBuf),
}

impl Restore {
    fn into_msg(self) -> String {
        match self {
            Restore::Failed(m) | Restore::Dirty(m) | Restore::Stranded(m, _) => m,
        }
    }
}

/// The outermost folder of `path` that is not there: the one that making
/// `path` starts with.
fn first_missing(path: &Path) -> Option<PathBuf> {
    let missing = path
        .ancestors()
        .take_while(|p| p.symlink_metadata().is_err());
    missing.last().map(PathBuf::from)
}

/// [`crate::fs_ops::recase`], or what a test puts in its place.
type Recase<'a> = &'a dyn Fn(&Path, &Path) -> Option<std::io::Result<()>>;

/// How one item is carried back: [`crate::fs_ops::move_path_no_overwrite`].
type MoveBack<'a> = &'a dyn Fn(&Path, &Path) -> std::io::Result<()>;

/// The temporary name (see [`crate::fs_ops::temp_sibling`]) that the file
/// numbered `id` has in the folder of `path`: `.hdir-tmp-<pid>-<n>-<name of
/// path>`, both ends checked as well as the number, which some drives (network,
/// FUSE) give out loosely.
fn parked(path: &Path, id: crate::permdel::FileId) -> Option<PathBuf> {
    let ours = format!(".hdir-tmp-{}-", std::process::id());
    let tail = format!(
        "-{}",
        crate::platform::truncated_name(path.file_name()?, 100).to_string_lossy()
    );
    let dir = path.parent()?;
    let names = fs::read_dir(dir).ok()?.flatten().map(|e| e.file_name());
    names
        .filter(|n| {
            let n = n.to_string_lossy();
            n.starts_with(&ours) && n.ends_with(&tail)
        })
        .map(|n| crate::platform::join_exact(dir, &n))
        .find(|p| crate::permdel::file_id(p, false).is_ok_and(|i| i == id))
}

/// Move `current` back to `target`, refusing to overwrite. What had to be
/// made for it goes to `anew`.
fn restore_with(
    current: &Path,
    target: &Path,
    anew: &mut Vec<PathBuf>,
    recase: Recase,
    move_back: MoveBack,
) -> Result<(), Restore> {
    let fail = |m: String| Restore::Failed(m);
    let id = |p: &Path| crate::permdel::file_id(p, false).ok();
    let was = id(current);
    if target.symlink_metadata().is_ok() {
        if let Some(done) = recase(current, target) {
            return done.map_err(|e| {
                let mut msg = crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}");
                // only when the file has left its place: a link left
                // under the temporary name beside it is no stranded file
                let left = was.filter(|&was| id(current) != Some(was));
                match left.and_then(|was| parked(current, was)) {
                    Some(at) => {
                        msg.push_str(crate::i18n::t(
                            " · 되돌리기를 다시 하면 원래 이름으로",
                            " · undo again to give it its old name",
                        ));
                        Restore::Stranded(msg, at)
                    }
                    None => fail(msg),
                }
            });
        }
        return Err(fail(crate::tr!(
            "되돌릴 수 없음: {} 이미 존재",
            "Cannot undo: {} already exists",
            crate::platform::shown(target)
        )));
    }
    // A merged-away source directory may be gone; recreate its parent chain.
    if let Some(parent) = target.parent().filter(|p| !p.exists()) {
        anew.extend(first_missing(parent));
        fs::create_dir_all(parent)
            .map_err(|e| fail(crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}")))?;
    }
    // Falls back to copy + remove across devices; never overwrites.
    let res = move_back(current, target).map_err(|e| {
        match e
            .get_ref()
            .and_then(|x| x.downcast_ref::<crate::fs_ops::CleanupFailed>())
        {
            Some(c) => Restore::Dirty(crate::tr!(
                "되돌림: 복사는 됐지만 원래 위치 정리 실패: {} (남음 {})",
                "Undone: copied back, but cleaning up the old location failed: {} (left {})",
                crate::platform::shown(&c.0),
                c.1
            )),
            None => fail(crate::tr!("되돌릴 수 없음: {e}", "Cannot undo: {e}")),
        }
    });
    if !matches!(res, Err(Restore::Failed(_))) && id(target) != was {
        anew.push(target.to_path_buf());
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_an_undo_takes_away_is_where_things_are_now() {
        let p = |s: &str| PathBuf::from(s);
        let of = |op: UndoOp| op.takes_away().1;
        assert_eq!(of(UndoOp::Mkdir { path: p("a") }), [p("a")]);
        let (from, to) = (p("old"), p("new"));
        assert_eq!(
            of(UndoOp::Rename {
                from,
                to,
                marks: Marks::default()
            }),
            [p("new")]
        );
        let pairs = vec![(p("a"), p("x/a")), (p("b"), p("x/b"))];
        let removed_dirs = vec![p("c")];
        assert_eq!(
            of(UndoOp::Move {
                pairs,
                removed_dirs,
                marks: Marks::default(),
            }),
            [p("x/a"), p("x/b")]
        );
        let pairs = vec![("a".to_string(), "b".to_string())];
        assert_eq!(
            of(UndoOp::BatchRename {
                dir: p("d"),
                pairs,
                marks: Default::default()
            }),
            [p("d").join("b")]
        );
        assert!(of(UndoOp::Trash { items: Vec::new() }).is_empty());
    }
    use crate::trash::{FakeTrash, TrashBackend};

    #[cfg(unix)]
    mod remote {
        use super::*;
        use crate::testutil::{FakeCmd, code, fail, ok, session};
        use std::sync::Arc;

        #[test]
        fn remote_mkdir_undo_runs_rmdir_remotely() {
            let f = FakeCmd::new(|_| ok(""));
            let s = session(Arc::clone(&f));
            let r = UndoStack::apply(UndoOp::RemoteMkdir {
                session: s,
                path: PathBuf::from("/srv/it's new"),
            });
            assert_eq!(r.message.unwrap(), "되돌림: 폴더 생성 취소 it's new");
            assert!(r.retry.is_none());
            assert_eq!(
                f.remote_cmds(),
                vec!["rmdir -- '/srv/it'\\''s new'".to_string()]
            );
        }

        #[test]
        fn remote_mkdir_undo_of_a_non_empty_dir_fails_without_retry() {
            let f = FakeCmd::new(|_| fail(1, "rmdir: failed: Directory not empty\n"));
            let r = UndoStack::apply(UndoOp::RemoteMkdir {
                session: session(f),
                path: PathBuf::from("/srv/d"),
            });
            assert!(r.message.unwrap_err().contains("not empty"));
            assert!(r.retry.is_none());
        }

        #[test]
        fn remote_new_file_undo_removes_it_only_while_empty() {
            let f = FakeCmd::new(|_| ok(""));
            let p = PathBuf::from("/srv/it's new");
            let r = UndoStack::apply(UndoOp::RemoteNewFile {
                session: session(Arc::clone(&f)),
                path: p.clone(),
            });
            assert_eq!(r.message.unwrap(), "되돌림: 파일 생성 취소 it's new");
            assert_eq!(
                f.remote_cmds(),
                vec![String::from_utf8(crate::remote::rm_empty_cmd(b"/srv/it's new")).unwrap()]
            );
            let f = FakeCmd::new(|_| code(crate::remote::NOT_EMPTY));
            let r = UndoStack::apply(UndoOp::RemoteNewFile {
                session: session(f),
                path: p,
            });
            assert!(r.message.unwrap_err().contains("비어 있지 않"));
            assert!(r.retry.is_none());
        }

        #[test]
        fn remote_rename_undo_moves_back_without_clobbering() {
            let f = FakeCmd::new(|_| ok(""));
            let s = session(Arc::clone(&f));
            let r = UndoStack::apply(UndoOp::RemoteRename {
                session: s,
                from: PathBuf::from("/srv/old"),
                to: PathBuf::from("/srv/new"),
            });
            assert_eq!(r.message.unwrap(), "되돌림: 이름 변경 new → old");
            assert_eq!(
                f.remote_cmds(),
                vec![
                    String::from_utf8(crate::remote::rename_cmd(b"/srv/new", b"/srv/old")).unwrap()
                ]
            );
        }

        #[test]
        fn remote_rename_undo_onto_an_existing_name_is_reported() {
            let f = FakeCmd::new(|_| code(crate::remote::RENAME_EXISTS));
            let r = UndoStack::apply(UndoOp::RemoteRename {
                session: session(f),
                from: PathBuf::from("/srv/old"),
                to: PathBuf::from("/srv/new"),
            });
            assert!(r.message.unwrap_err().contains("이미 존재함"));
        }

        #[test]
        fn a_dropped_connection_keeps_the_op_for_a_retry() {
            let f = FakeCmd::new(|_| code(255));
            let op = UndoOp::RemoteMkdir {
                session: session(f),
                path: PathBuf::from("/srv/d"),
            };
            let r = UndoStack::apply(op.clone());
            assert!(r.message.is_err());
            assert_eq!(r.retry, Some(op));
        }
    }

    fn assert_send<T: Send>() {}

    #[test]
    fn undo_op_and_applied_are_send() {
        assert_send::<UndoOp>();
        assert_send::<UndoApplied>();
    }

    #[test]
    fn apply_reverses_without_a_stack_and_pop_is_lifo() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::write(&b, "1").unwrap();
        let r = UndoStack::apply(UndoOp::Rename {
            from: a.clone(),
            to: b.clone(),
            marks: Marks::default(),
        });
        assert_eq!(r.message.unwrap(), "되돌림: 이름 변경 b → a");
        assert!(r.retry.is_none() && a.exists());
        let mut u = UndoStack::default();
        assert!(u.pop().is_none());
        u.push(trash_op(1));
        u.push(trash_op(2));
        assert_eq!(u.pop(), Some(trash_op(2)));
        assert_eq!(u.len(), 1);
    }

    #[test]
    fn apply_partial_failure_returns_retry_op() {
        let t = tempfile::tempdir().unwrap();
        let (o, n) = (t.path().join("o"), t.path().join("n"));
        fs::write(&n, "2").unwrap();
        fs::write(&o, "blocker").unwrap();
        let r = UndoStack::apply(UndoOp::Move {
            pairs: vec![(o.clone(), n.clone())],
            removed_dirs: vec![],
            marks: Marks::default(),
        });
        assert!(r.message.is_err());
        assert_eq!(
            r.retry,
            Some(UndoOp::Move {
                pairs: vec![(o, n)],
                removed_dirs: vec![],
                marks: Marks::default(),
            })
        );
    }

    #[test]
    fn dir_and_pair_failures_together_do_not_underflow() {
        let t = tempfile::tempdir().unwrap();
        let (o, n) = (t.path().join("o"), t.path().join("n"));
        fs::write(&n, "2").unwrap();
        fs::write(&o, "blocker").unwrap();
        let d1 = t.path().join("d1");
        let d2 = t.path().join("d2");
        let deny = |_: &Path| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        let r = apply_with(
            UndoOp::Move {
                pairs: vec![(o, n)],
                removed_dirs: vec![d1, d2],
                marks: Marks::default(),
            },
            &deny,
            None,
            &crate::fs_ops::recase,
            &crate::fs_ops::move_path_no_overwrite,
        );
        let e = r.message.unwrap_err();
        assert!(e.contains("(0/3)"), "{e}");
    }

    #[test]
    fn a_move_undone_but_not_cleaned_up_is_still_one_that_came_back() {
        let t = tempfile::tempdir().unwrap();
        let (o, n) = (t.path().join("원 래 'o'"), t.path().join("n"));
        fs::write(&n, "1").unwrap();
        // as across devices, when the old place cannot be removed
        let dirty = |from: &Path, to: &Path| -> std::io::Result<()> {
            fs::copy(from, to)?;
            Err(std::io::Error::other(crate::fs_ops::CleanupFailed(
                from.to_path_buf(),
                "denied".to_string(),
            )))
        };
        let r = apply_with(
            UndoOp::Move {
                pairs: vec![(o.clone(), n.clone())],
                removed_dirs: vec![],
                marks: Marks::default(),
            },
            &|d| fs::create_dir_all(d),
            None,
            &crate::fs_ops::recase,
            &dirty,
        );
        assert!(r.message.is_err());
        assert_eq!(r.back, [(n, o)], "favorites follow it");
        assert_eq!(r.retry, None);
    }

    #[test]
    fn failed_removed_dirs_are_kept_for_retry() {
        let t = tempfile::tempdir().unwrap();
        let (good, bad) = (t.path().join("good"), t.path().join("bad"));
        let selective = |d: &Path| {
            if d.ends_with("bad") {
                Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
            } else {
                fs::create_dir_all(d)
            }
        };
        let r = apply_with(
            UndoOp::Move {
                pairs: vec![],
                removed_dirs: vec![good.clone(), bad.clone()],
                marks: Marks::default(),
            },
            &selective,
            None,
            &crate::fs_ops::recase,
            &crate::fs_ops::move_path_no_overwrite,
        );
        assert!(good.is_dir());
        assert!(r.message.unwrap_err().contains("(1/2)"));
        assert_eq!(
            r.retry,
            Some(UndoOp::Move {
                pairs: vec![],
                removed_dirs: vec![bad],
                marks: Marks::default(),
            })
        );
    }

    fn s(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn mkdir_undo_removes_empty_dir() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("새폴더");
        fs::create_dir(&d).unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Mkdir { path: d.clone() });
        let msg = u.undo().unwrap();
        assert_eq!(msg, "되돌림: 폴더 생성 취소 새폴더");
        assert!(!d.exists());
        assert!(u.is_empty());
    }

    #[test]
    fn new_file_undo_removes_only_a_file_that_is_still_empty() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("새 파일.txt");
        fs::write(&p, "").unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::NewFile { path: p.clone() });
        assert_eq!(u.undo().unwrap(), "되돌림: 파일 생성 취소 새 파일.txt");
        assert!(!p.exists());

        fs::write(&p, "typed since").unwrap();
        u.push(UndoOp::NewFile { path: p.clone() });
        assert!(u.undo().unwrap_err().contains("비어 있지 않"));
        assert_eq!(fs::read(&p).unwrap(), b"typed since");
        assert!(u.is_empty());

        // something else took the name, or it is gone
        fs::remove_file(&p).unwrap();
        u.push(UndoOp::NewFile { path: p.clone() });
        assert!(u.undo().is_err());
        fs::create_dir(&p).unwrap();
        u.push(UndoOp::NewFile { path: p.clone() });
        assert!(u.undo().is_err());
        assert!(p.is_dir());

        // a link to an empty file is not the file that was made
        #[cfg(unix)]
        {
            let target = t.path().join("target");
            fs::write(&target, "").unwrap();
            let link = t.path().join("link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            u.push(UndoOp::NewFile { path: link.clone() });
            assert!(u.undo().is_err());
            assert!(link.symlink_metadata().is_ok() && target.exists());
        }
    }

    #[test]
    fn mkdir_undo_non_empty_errors_and_drops_op() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir(&d).unwrap();
        fs::write(d.join("x"), "1").unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Mkdir { path: d.clone() });
        assert!(u.undo().is_err());
        assert!(d.join("x").exists());
        assert!(u.is_empty());
    }

    // macOS's rmdir takes `._` files along when nothing else is in the folder
    #[test]
    fn mkdir_undo_keeps_a_folder_that_holds_a_dot_underscore_file_and_says_why() {
        use crate::i18n::{Lang, with_lang};
        for (lang, why) in [
            (Lang::Ko, "새 폴더에 내용이 있어 지우지 않음"),
            (Lang::En, "새 폴더 is not empty, so it was not removed"),
        ] {
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("새 폴더");
            fs::create_dir(&d).unwrap();
            fs::write(d.join("._x"), "theirs").unwrap();
            let mut u = UndoStack::default();
            u.push(UndoOp::Mkdir { path: d.clone() });
            let said = with_lang(lang, || u.undo()).unwrap_err();
            assert_eq!(fs::read_to_string(d.join("._x")).unwrap(), "theirs");
            assert!(said.contains(why), "{said}");
        }
    }

    #[test]
    fn rename_undo_restores() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::write(&b, "1").unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Rename {
            from: a.clone(),
            to: b.clone(),
            marks: Marks::default(),
        });
        assert_eq!(u.undo().unwrap(), "되돌림: 이름 변경 b → a");
        assert!(a.exists() && !b.exists());
    }

    /// Where names ignore case, the old name "exists": as the file itself.
    #[test]
    fn a_rename_that_changed_only_the_case_is_undone() {
        let t = tempfile::tempdir().unwrap();
        let at = |n: &str| t.path().join(n);
        let mut names = Vec::new();
        for (old, new, dir) in [("foo", "Foo", false), ("sub", "SUB", true)] {
            match dir {
                true => fs::create_dir(at(old)).unwrap(),
                false => fs::write(at(old), "1").unwrap(),
            }
            let to = crate::fs_ops::rename(&at(old), new).unwrap();
            let mut marks = Marks::default();
            marks.note(&to);
            let (from, moved) = (at(old), old == "sub");
            let mut u = UndoStack::default();
            u.push(match moved {
                true => UndoOp::Move {
                    pairs: vec![(from, to)],
                    removed_dirs: Vec::new(),
                    marks,
                },
                false => UndoOp::Rename { from, to, marks },
            });
            u.undo().unwrap();
            names.push(old.to_string());
            let mut now: Vec<String> = fs::read_dir(t.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            now.sort();
            assert_eq!(now, names);
        }
    }

    /// The same without such a drive: the name that is there is asked about.
    #[test]
    fn a_name_in_the_way_may_be_the_file_itself() {
        let t = tempfile::tempdir().unwrap();
        let (now, old) = (t.path().join("now"), t.path().join("old"));
        fs::write(&now, "").unwrap();
        fs::write(&old, "").unwrap();
        let go = |answer: fn() -> Option<std::io::Result<()>>| {
            let asked = std::cell::Cell::new(false);
            let recase = |a: &Path, b: &Path| {
                assert_eq!((a, b), (now.as_path(), old.as_path()));
                asked.set(true);
                answer()
            };
            let move_back = &crate::fs_ops::move_path_no_overwrite;
            let res = restore_with(&now, &old, &mut Vec::new(), &recase, move_back);
            assert!(asked.get());
            res.map_err(Restore::into_msg)
        };
        assert_eq!(go(|| Some(Ok(()))), Ok(()));
        assert!(go(|| None).unwrap_err().contains("이미 존재"));
        let no = go(|| Some(Err(std::io::Error::other("no"))));
        assert!(no.unwrap_err().ends_with(": no"));
        assert!(now.exists() && old.exists());
    }

    /// Only where names ignore case is the old name "there" after a change of
    /// case, so only there does an undo ask [`crate::fs_ops::recase`].
    #[test]
    fn only_a_drive_that_ignores_case_asks_about_a_change_of_case() {
        let t = tempfile::tempdir().unwrap();
        // the drive, not the system, decides: a Mac may have a case-sensitive
        // volume, and a Linux a folder that ignores case
        fs::write(t.path().join("probe"), "").unwrap();
        let ignores_case = t.path().join("PROBE").exists();
        fs::remove_file(t.path().join("probe")).unwrap();
        let from = t.path().join("foo");
        fs::write(&from, "1").unwrap();
        let to = crate::fs_ops::rename(&from, "Foo").unwrap();
        let took = std::cell::Cell::new(false);
        let recase = |a: &Path, b: &Path| {
            let done = crate::fs_ops::recase(a, b);
            took.set(done.is_some());
            done
        };
        let move_back = &crate::fs_ops::move_path_no_overwrite;
        let res = restore_with(&to, &from, &mut Vec::new(), &recase, move_back);
        assert!(res.is_ok());
        assert_eq!(took.get(), ignores_case);
        assert_eq!(listing(t.path()), ["foo"]);
    }

    /// The names in `dir`, as the drive spells them.
    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A change of case only whose second step and way back both fail: the
    /// file stays under the temporary name.
    fn half_way(from: &Path, _to: &Path) -> Option<std::io::Result<()>> {
        fs::rename(from, crate::fs_ops::temp_sibling(from)).unwrap();
        Some(Err(std::io::Error::other("no")))
    }

    /// `a` was renamed to `A`, or moved there.
    fn recased(dir: &Path, moved: bool) -> UndoOp {
        let (from, to) = (dir.join("a"), dir.join("A"));
        fs::write(&to, "the file").unwrap();
        let mut marks = Marks::default();
        marks.note(&to);
        // (a drive that tells case apart needs a file there to ask about)
        if !from.exists() {
            fs::write(&from, "in the way").unwrap();
        }
        match moved {
            true => UndoOp::Move {
                pairs: vec![(from, to)],
                removed_dirs: Vec::new(),
                marks,
            },
            false => UndoOp::Rename { from, to, marks },
        }
    }

    #[test]
    fn a_file_left_under_a_temporary_name_is_told_and_can_be_undone_again() {
        for moved in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let (from, to) = (t.path().join("a"), t.path().join("A"));
            let op = recased(t.path(), moved);
            let create_dir = |d: &Path| fs::create_dir_all(d);
            let done = apply_with(
                op,
                &create_dir,
                None,
                &half_way,
                &crate::fs_ops::move_path_no_overwrite,
            );
            let said = done.message.unwrap_err();
            assert!(said.contains("no"), "{said}");
            let [(now, was)] = &done.stranded[..] else {
                panic!("{:?}", done.stranded)
            };
            assert!(now.starts_with(".hdir-tmp-") && was == "a", "{now} {was}");
            assert_eq!(done.moved, [(to, t.path().join(now))]);
            // the name is free again
            let _ = fs::remove_file(&from);
            let again = UndoStack::apply(done.retry.expect("to try again"));
            assert!(again.message.is_ok(), "{:?}", again.message);
            assert_eq!(listing(t.path()), ["a"]);
            assert_eq!(fs::read_to_string(&from).unwrap(), "the file");
        }
    }

    #[test]
    fn a_change_of_case_that_fails_with_the_file_in_place_strands_nothing() {
        let t = tempfile::tempdir().unwrap();
        // left over from before: not this file
        let old = crate::fs_ops::temp_sibling(&t.path().join("A"));
        fs::write(old, "left over").unwrap();
        let create_dir = |d: &Path| fs::create_dir_all(d);
        let op = recased(t.path(), false);
        let fails = |_: &Path, _: &Path| Some(Err(std::io::Error::other("no")));
        let done = apply_with(
            op,
            &create_dir,
            None,
            &fails,
            &crate::fs_ops::move_path_no_overwrite,
        );
        assert!(done.message.is_err());
        assert!(done.stranded.is_empty() && done.moved.is_empty());
        assert_eq!(done.retry, None);
    }

    /// Several names that differ from the old ones only as `pairs` do: undone,
    /// the folder has the old ones again.
    fn batch_there_and_back(pairs: &[(String, String)]) {
        let (mut olds, mut news): (Vec<String>, Vec<String>) = pairs.iter().cloned().unzip();
        olds.sort();
        news.sort();
        for as_list in [false, true] {
            let t = tempfile::tempdir().unwrap();
            for old in &olds {
                fs::write(t.path().join(old), old).unwrap();
            }
            let fold = crate::rename::Rules::default().fold_case;
            let marks = std::cell::RefCell::default();
            crate::rename::apply_marked(t.path(), pairs, fold, &marks).unwrap();
            assert_eq!(listing(t.path()), news);
            let (dir, marks) = (t.path().to_path_buf(), marks.into_inner());
            let pairs = pairs.to_vec();
            let done = UndoStack::apply(match as_list {
                true => UndoOp::BatchRenameIn {
                    root: dir.clone(),
                    groups: vec![crate::rename::Group { dir, pairs }],
                    marks,
                },
                false => UndoOp::BatchRename { dir, pairs, marks },
            });
            assert!(done.message.is_ok(), "{:?}", done.message);
            assert!(done.stranded.is_empty());
            assert_eq!(listing(t.path()), olds);
            for old in &olds {
                assert_eq!(&fs::read_to_string(t.path().join(old)).unwrap(), old);
            }
        }
    }

    #[test]
    fn a_batch_rename_of_the_case_only_is_undone() {
        batch_there_and_back(&pairs(&[("foo", "Foo"), ("BAR", "bar"), ("한a", "한A")]));
    }

    /// The same letters, composed (NFC) or not (NFD).
    #[test]
    fn a_batch_rename_of_the_composition_only_is_undone() {
        use unicode_normalization::UnicodeNormalization;
        let nfc = |s: &str| s.nfc().collect::<String>();
        let nfd = |s: &str| s.nfd().collect::<String>();
        let (a, b) = ("가 'a'.txt", "나.txt");
        assert_ne!(nfc(a), nfd(a));
        batch_there_and_back(&[(nfd(a), nfc(a)), (nfc(b), nfd(b))]);
    }

    #[test]
    fn rename_undo_never_overwrites() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        fs::write(&a, "old").unwrap();
        fs::write(&b, "new").unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Rename {
            from: a.clone(),
            to: b.clone(),
            marks: Marks::default(),
        });
        let e = u.undo().unwrap_err();
        assert_eq!(e, format!("되돌릴 수 없음: {} 이미 존재", s(&a)));
        assert_eq!(fs::read_to_string(&a).unwrap(), "old");
        assert_eq!(fs::read_to_string(&b).unwrap(), "new");
        assert!(u.is_empty());
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn batch_rename_undo_restores_a_swap_in_one_step() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "A").unwrap();
        fs::write(t.path().join("b c"), "B").unwrap();
        // the batch swapped them (names now hold the other's content)
        crate::rename::apply(t.path(), &pairs(&[("a", "b c"), ("b c", "a")]), false).unwrap();
        assert_eq!(fs::read_to_string(t.path().join("a")).unwrap(), "B");
        let mut u = UndoStack::default();
        u.push(UndoOp::BatchRename {
            dir: t.path().to_path_buf(),
            pairs: pairs(&[("a", "b c"), ("b c", "a")]),
            marks: Default::default(),
        });
        assert_eq!(u.len(), 1);
        let msg = u.undo().unwrap();
        assert!(msg.contains('2'), "{msg}");
        assert_eq!(fs::read_to_string(t.path().join("a")).unwrap(), "A");
        assert_eq!(fs::read_to_string(t.path().join("b c")).unwrap(), "B");
        assert!(u.is_empty());
    }

    #[test]
    fn batch_rename_undo_restores_what_it_can_and_reports_the_rest_by_name() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("x"), "X").unwrap();
        fs::write(t.path().join("y"), "Y").unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::BatchRename {
            dir: t.path().to_path_buf(),
            pairs: pairs(&[("old1", "x"), ("old2", "y")]),
            marks: Default::default(),
        });
        // something took the old name meanwhile
        fs::write(t.path().join("old2"), "other").unwrap();
        let e = u.undo().unwrap_err();
        assert!(e.contains("1/2") && e.contains("old2"), "{e}");
        assert!(t.path().join("old1").exists(), "x is back as old1");
        assert!(t.path().join("y").exists());
        assert!(u.is_empty(), "a failed retry is not kept");
    }

    #[test]
    fn a_name_that_stays_taken_does_not_block_the_older_entries() {
        let t = tempfile::tempdir().unwrap();
        let older = t.path().join("made");
        fs::create_dir(&older).unwrap();
        fs::write(t.path().join("a"), "A").unwrap();
        crate::rename::apply(t.path(), &pairs(&[("a", "x")]), false).unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Mkdir {
            path: older.clone(),
        });
        u.push(UndoOp::BatchRename {
            dir: t.path().to_path_buf(),
            pairs: pairs(&[("a", "x")]),
            marks: Default::default(),
        });
        fs::write(t.path().join("a"), "new a").unwrap();
        let e = u.undo().unwrap_err();
        assert!(e.contains('a'), "{e}");
        assert_eq!(fs::read_to_string(t.path().join("a")).unwrap(), "new a");
        assert!(t.path().join("x").exists());
        // the next Ctrl+Z reaches the older entry
        u.undo().unwrap();
        assert!(!older.exists());
        assert!(u.is_empty());
    }

    #[test]
    fn batch_rename_undo_skips_a_file_that_is_gone_and_never_wedges_the_stack() {
        let t = tempfile::tempdir().unwrap();
        let older = t.path().join("made");
        fs::create_dir(&older).unwrap();
        fs::write(t.path().join("a"), "A").unwrap();
        fs::write(t.path().join("b"), "B").unwrap();
        crate::rename::apply(t.path(), &pairs(&[("a", "n1"), ("b", "n2")]), false).unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Mkdir {
            path: older.clone(),
        });
        u.push(UndoOp::BatchRename {
            dir: t.path().to_path_buf(),
            pairs: pairs(&[("a", "n1"), ("b", "n2")]),
            marks: Default::default(),
        });
        // one renamed file is deleted outside the program
        fs::remove_file(t.path().join("n2")).unwrap();
        let msg = u.undo().unwrap();
        assert!(msg.contains('1'), "{msg}");
        assert_eq!(fs::read_to_string(t.path().join("a")).unwrap(), "A");
        assert!(!t.path().join("b").exists());
        // the entry is consumed: the next undo reaches the older one
        assert_eq!(u.len(), 1);
        u.undo().unwrap();
        assert!(!older.exists());
        assert!(u.is_empty());
    }

    #[test]
    fn batch_rename_undo_with_everything_gone_still_consumes_the_entry() {
        let t = tempfile::tempdir().unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::BatchRename {
            dir: t.path().join("vanished"),
            pairs: pairs(&[("a", "n1")]),
            marks: Default::default(),
        });
        // nothing was restored: a warning, not a success, and the entry goes
        let e = u.undo().unwrap_err();
        assert!(e.contains('1'), "{e}");
        assert!(u.is_empty());
    }

    fn stranded_err() -> crate::rename::BatchError {
        crate::rename::BatchError {
            message: "m (t1 (a))".into(),
            cause: "m".into(),
            rolled_back: false,
            // the step `x -> tmp` stayed
            stranded: vec![(".hdir-rename-x.1.tmp".into(), "x".into())],
            moved: Vec::new(),
        }
    }

    #[test]
    fn a_batch_undo_that_cannot_roll_back_hands_over_the_stranded_names() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("x"), "X").unwrap();
        let ps = pairs(&[("a", "x")]);
        let none = Marks::default();
        let r = undo_batch_rename_with(t.path().to_path_buf(), ps, &none, &|_, _| {
            Err(stranded_err())
        });
        // where it is and the name it is to get back
        assert_eq!(r.stranded, pairs(&[(".hdir-rename-x.1.tmp", "a")]));
        let at = |n: &str| t.path().join(n);
        assert_eq!(r.moved, [(at("x"), at(".hdir-rename-x.1.tmp"))]);
        assert!(r.retry.is_none());
        let m = r.message.unwrap_err();
        assert!(m.contains('m') && !m.contains("t1 (a)"), "{m}");
    }

    #[test]
    fn the_one_by_one_pass_also_stops_on_a_failed_rollback() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("x"), "X").unwrap();
        fs::write(t.path().join("y"), "Y").unwrap();
        let calls = std::cell::Cell::new(0);
        let plain = crate::rename::BatchError {
            message: "m".into(),
            cause: "m".into(),
            rolled_back: true,
            stranded: Vec::new(),
            moved: Vec::new(),
        };
        let r = undo_batch_rename_with(
            t.path().to_path_buf(),
            pairs(&[("a", "x"), ("b", "y")]),
            &Marks::default(),
            &|_, _| {
                calls.set(calls.get() + 1);
                match calls.get() {
                    1 => Err(plain.clone()),
                    2 => Err(stranded_err()),
                    _ => panic!("went on after a stranded file"),
                }
            },
        );
        assert_eq!(r.stranded.len(), 1);
        assert!(r.retry.is_none());
        // `y` was not tried, and that is said
        let said = r.message.unwrap_err();
        assert!(said.ends_with("안 됨: b"), "{said}");
    }

    // ---- HDIR-294 ----

    #[test]
    fn a_batch_stuck_half_way_says_where_each_file_is() {
        let t = tempfile::tempdir().unwrap();
        for n in ["x", "y", "z"] {
            fs::write(t.path().join(n), n).unwrap();
        }
        // y -> b was done and stayed; x -> a failed; z was not reached
        let r = undo_batch_rename_with(
            t.path().to_path_buf(),
            pairs(&[("a", "x"), ("b", "y"), ("c", "z")]),
            &Marks::default(),
            &|_, _| {
                Err(crate::rename::BatchError {
                    stranded: pairs(&[("b", "y")]),
                    ..stranded_err()
                })
            },
        );
        assert_eq!(r.stranded, pairs(&[("x", "a"), ("z", "c")]), "now, before");
        assert_eq!(r.moved, [(t.path().join("y"), t.path().join("b"))]);
        let said = r.message.unwrap_err();
        assert!(said.contains("1개는 되돌림"), "{said}");
    }

    /// `a` and `c` were renamed to `b` and `d`, in one folder or as a list.
    fn renamed_two(dir: &Path, as_list: bool) -> UndoOp {
        let ps = pairs(&[("a", "b"), ("c", "d")]);
        for (old, _) in &ps {
            fs::write(dir.join(old), old).unwrap();
        }
        let marks = std::cell::RefCell::default();
        crate::rename::apply_marked(dir, &ps, false, &marks).unwrap();
        let group = crate::rename::Group {
            dir: dir.to_path_buf(),
            pairs: ps.clone(),
        };
        let groups = vec![group];
        let marks = marks.into_inner();
        match as_list {
            true => UndoOp::BatchRenameIn {
                root: dir.to_path_buf(),
                groups,
                marks,
            },
            false => UndoOp::BatchRename {
                dir: dir.to_path_buf(),
                pairs: ps,
                marks,
            },
        }
    }

    #[test]
    fn a_batch_undo_leaves_another_file_with_the_new_name_alone() {
        for as_list in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let at = |n: &str| t.path().join(n);
            let op = renamed_two(t.path(), as_list);
            // outside, `b` goes elsewhere and a new `b` is made
            fs::rename(at("b"), at("elsewhere")).unwrap();
            fs::write(at("b"), "another file").unwrap();
            let done = UndoStack::apply(op);
            let said = done.message.unwrap_err();
            assert!(said.contains("1개") && said.ends_with(": b"), "{said}");
            assert_eq!(fs::read_to_string(at("b")).unwrap(), "another file");
            assert!(!at("a").exists());
            assert_eq!(fs::read_to_string(at("c")).unwrap(), "c");
            assert_eq!(done.moved, [(at("d"), at("c"))]);
        }
    }

    #[test]
    fn a_batch_undo_takes_back_a_file_edited_in_place() {
        let t = tempfile::tempdir().unwrap();
        let op = renamed_two(t.path(), false);
        fs::write(t.path().join("b"), "edited, and longer").unwrap();
        assert!(UndoStack::apply(op).message.is_ok());
        let a = fs::read_to_string(t.path().join("a")).unwrap();
        assert_eq!(a, "edited, and longer");
    }

    #[test]
    fn a_new_file_with_the_number_of_a_deleted_one_is_another() {
        let t = tempfile::tempdir().unwrap();
        let op = renamed_two(t.path(), false);
        let b = t.path().join("b");
        let made = |p: &Path| fs::metadata(p).and_then(|m| m.created()).ok();
        let (then, id) = (made(&b), crate::permdel::file_id(&b, false).unwrap());
        fs::remove_file(&b).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        fs::write(&b, "another file").unwrap();
        if crate::permdel::file_id(&b, false).unwrap() == id && then.is_none() {
            return; // a drive that cannot tell them apart
        }
        assert!(UndoStack::apply(op).message.is_err());
        assert_eq!(fs::read_to_string(&b).unwrap(), "another file");
    }

    #[test]
    fn a_batch_undo_with_only_other_files_does_nothing() {
        let t = tempfile::tempdir().unwrap();
        let op = renamed_two(t.path(), false);
        for n in ["b", "d"] {
            let p = t.path().join(n);
            fs::rename(&p, t.path().join(format!("{n}-old"))).unwrap();
            fs::write(&p, "another file").unwrap();
        }
        let done = UndoStack::apply(op);
        let said = done.message.unwrap_err();
        assert!(said.contains("되돌릴 것이 없음"), "{said}");
        assert!(said.ends_with(": b, d"), "{said}");
        assert!(done.moved.is_empty());
    }

    /// `o1` and `o2` were moved to `n1` and `n2`.
    fn moved_two(dir: &Path) -> UndoOp {
        let mut marks = Marks::default();
        let mut pairs = Vec::new();
        for n in ["1", "2"] {
            let new = dir.join(format!("n{n}"));
            fs::write(&new, n).unwrap();
            marks.note(&new);
            pairs.push((dir.join(format!("o{n}")), new));
        }
        UndoOp::Move {
            pairs,
            removed_dirs: vec![],
            marks,
        }
    }

    /// Something else puts its own file in the place of `p`.
    fn replace(p: &Path) {
        fs::rename(p, p.with_extension("old")).unwrap();
        fs::write(p, "another file").unwrap();
    }

    #[test]
    fn a_move_undo_leaves_another_file_alone_and_is_not_kept_for_it() {
        let t = tempfile::tempdir().unwrap();
        let op = moved_two(t.path());
        let at = |n: &str| t.path().join(n);
        replace(&at("n1"));
        let done = UndoStack::apply(op);
        let said = done.message.unwrap_err();
        assert!(
            said.contains("이동 1개") && said.ends_with(": n1"),
            "{said}"
        );
        assert_eq!(fs::read_to_string(at("n1")).unwrap(), "another file");
        assert!(!at("o1").exists() && at("o2").exists());
        assert_eq!(done.retry, None);
    }

    #[test]
    fn a_move_undo_with_only_other_files_does_nothing() {
        let t = tempfile::tempdir().unwrap();
        let op = moved_two(t.path());
        for n in ["n1", "n2"] {
            replace(&t.path().join(n));
        }
        let done = UndoStack::apply(op);
        let said = done.message.unwrap_err();
        assert!(
            said.contains("되돌릴 것이 없음") && said.ends_with(": n1, n2"),
            "{said}"
        );
        assert_eq!(done.retry, None);
    }

    #[test]
    fn a_move_undo_tried_again_still_knows_the_file() {
        let t = tempfile::tempdir().unwrap();
        let op = moved_two(t.path());
        let at = |n: &str| t.path().join(n);
        fs::write(at("n1"), "edited in place").unwrap();
        fs::write(at("o2"), "blocker").unwrap();
        let done = UndoStack::apply(op);
        assert!(done.message.unwrap_err().contains("(1/2)"));
        assert_eq!(fs::read_to_string(at("o1")).unwrap(), "edited in place");
        fs::remove_file(at("o2")).unwrap();
        replace(&at("n2"));
        assert!(UndoStack::apply(done.retry.unwrap()).message.is_err());
        assert_eq!(fs::read_to_string(at("n2")).unwrap(), "another file");
        assert!(!at("o2").exists());
    }

    /// The undo of a merge makes the folder again: the rename before it is
    /// still undone.
    #[test]
    fn an_older_undo_takes_a_folder_that_the_newer_one_made_again() {
        let t = tempfile::tempdir().unwrap();
        let at = |n: &str| t.path().join(n);
        fs::create_dir_all(at("k/sub")).unwrap();
        fs::write(at("k/in"), "in").unwrap();
        let mut u = UndoStack::default();
        // `k/x` was `k/y`, then `k` was `a`
        let mut inner = Marks::default();
        fs::write(at("k/x"), "x").unwrap();
        inner.note(&at("k/x"));
        u.push(UndoOp::Rename {
            from: at("k/y"),
            to: at("k/x"),
            marks: inner,
        });
        let mut marks = Marks::default();
        marks.note(&at("k"));
        u.push(UndoOp::Rename {
            from: at("a"),
            to: at("k"),
            marks,
        });
        // `k` goes into `d`, which has one: what is in it moves by itself
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut pairs = Vec::new();
        fs::create_dir_all(at("d/k")).unwrap();
        for n in ["in", "sub", "x"] {
            fs::rename(at("k").join(n), at("d/k").join(n)).unwrap();
            pairs.push((at("k").join(n), at("d/k").join(n)));
        }
        fs::remove_dir(at("k")).unwrap();
        u.push(UndoOp::Move {
            pairs,
            removed_dirs: vec![at("k")],
            marks: Marks::default(),
        });
        for left in [2, 1] {
            u.undo().unwrap();
            assert_eq!(u.len(), left);
        }
        assert!(at("a/in").exists() && !at("k").exists());
        // (its folder has its first name again)
        fs::rename(at("a"), at("k")).unwrap();
        u.undo().unwrap();
        assert!(at("k/y").exists());
    }

    /// An entry knows its files by the folder names of its time.
    #[test]
    fn what_is_made_anew_is_followed_through_the_older_renames() {
        let t = tempfile::tempdir().unwrap();
        let at = |n: &str| t.path().join(n);
        for d in ["was", "e"] {
            fs::create_dir(at(d)).unwrap();
        }
        let mut u = UndoStack::default();
        let mut go = |from: &str, to: &str| {
            fs::rename(at(from), at(to)).unwrap();
            let mut marks = Marks::default();
            marks.note(&at(to));
            u.push(UndoOp::Rename {
                from: at(from),
                to: at(to),
                marks,
            });
        };
        for f in ["was/y", "e/one", "other"] {
            fs::write(at(f), f).unwrap();
        }
        go("e/one", "e/two");
        go("other", "last");
        go("was/y", "was/x");
        go("e/two", "was/two"); // from another folder into this one
        go("was", "now");
        // all of `now` is copied: other files with the same names
        for f in ["now/x", "now/two", "last"] {
            replace(&at(f));
        }
        u.made_anew(&[at("now")]);
        for _ in ["now", "was/two", "was/x"] {
            u.undo().unwrap();
        }
        assert!(u.undo().unwrap_err().ends_with(": last"), "not in it");
        u.undo().unwrap();
        assert!(at("was/y").exists() && at("e/one").exists());
    }

    /// What was made anew is known again by what it is now, wherever the newer
    /// entries have brought it: a file put there later is another.
    #[test]
    fn what_was_made_anew_is_known_again() {
        let t = tempfile::tempdir().unwrap();
        let at = |n: &str| t.path().join(n);
        fs::create_dir(at("was")).unwrap();
        let mut u = UndoStack::default();
        let mut go = |from: &str, to: &str| {
            fs::rename(at(from), at(to)).unwrap();
            let mut marks = Marks::default();
            marks.note(&at(to));
            u.push(UndoOp::Rename {
                from: at(from),
                to: at(to),
                marks,
            });
        };
        for f in ["was/a", "was/c"] {
            fs::write(at(f), f).unwrap();
        }
        go("was/a", "was/b");
        go("was/c", "was/d");
        go("was", "now");
        for f in ["now/b", "now/d"] {
            replace(&at(f));
        }
        u.made_anew(&[at("now")]);
        // the user's own, after it
        fs::write(at("now/d"), "written later, by the user").unwrap();
        fs::rename(at("now/b"), at("now/kept")).unwrap();
        fs::write(at("now/b"), "the user's own").unwrap();
        u.undo().unwrap();
        u.undo().unwrap();
        assert!(at("was/c").exists(), "edited in place");
        assert!(u.undo().unwrap_err().ends_with(": b"));
        assert!(!at("was/a").exists());
    }

    /// Its folder is made anew while the file is still in the trash.
    #[test]
    fn what_comes_back_later_is_known_again_too() {
        let t = tempfile::tempdir().unwrap();
        let at = |n: &str| t.path().join(n);
        fs::create_dir(at("d")).unwrap();
        fs::write(at("d/b"), "the file").unwrap();
        let mut marks = Marks::default();
        marks.note(&at("d/b"));
        let mut u = UndoStack::default();
        u.push(UndoOp::Rename {
            from: at("d/a"),
            to: at("d/b"),
            marks,
        });
        fs::rename(at("d/b"), at("trash")).unwrap();
        u.made_anew(&[at("d")]);
        fs::copy(at("trash"), at("d/b")).unwrap();
        u.made_anew(&[at("d/b")]);
        fs::rename(at("d/b"), at("d/kept")).unwrap();
        fs::write(at("d/b"), "the user's own file").unwrap();
        assert!(u.undo().unwrap_err().ends_with(": b"));
    }

    #[test]
    fn what_is_made_anew_is_no_other_file_nor_is_what_is_in_it() {
        let t = tempfile::tempdir().unwrap();
        let at = |n: &str| t.path().join(n);
        fs::create_dir(at("k")).unwrap();
        let mut u = UndoStack::default();
        let mut one = |n: &str| {
            fs::write(at(n), n).unwrap();
            let mut marks = Marks::default();
            marks.note(&at(n));
            replace(&at(n));
            u.push(UndoOp::Rename {
                from: at("free"),
                to: at(n),
                marks,
            });
        };
        one("kk");
        one("k/in");
        u.made_anew(&[at("k")]);
        assert!(u.undo().is_ok());
        assert!(u.undo().unwrap_err().ends_with(": kk"), "only below it");
    }

    #[test]
    fn an_item_from_the_trash_is_made_anew() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.txt");
        fs::write(&a, "A").unwrap();
        let op = trash_files(&store, &[&a]);
        assert_eq!(UndoStack::apply_with_store(op, &store).anew, [a]);
    }

    #[test]
    fn a_move_undo_leaves_another_folder_alone() {
        let t = tempfile::tempdir().unwrap();
        // (a drive that keeps no time of creation cannot tell folders apart:
        // a file in the place of the folder is another everywhere)
        let tells = fs::metadata(t.path()).unwrap().created().is_ok();
        for folder in [true, false] {
            if folder && !tells {
                continue;
            }
            let dir = t.path().join(folder.to_string());
            let (from, to) = (dir.join("a"), dir.join("b"));
            fs::create_dir_all(&to).unwrap();
            let mut marks = Marks::default();
            marks.note(&to);
            fs::rename(&to, dir.join("kept")).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            match folder {
                true => fs::create_dir(&to).unwrap(),
                false => fs::write(&to, "").unwrap(),
            }
            let done = UndoStack::apply(UndoOp::Move {
                pairs: vec![(from.clone(), to.clone())],
                // a source folder is not made again for nothing
                removed_dirs: vec![dir.join("src")],
                marks,
            });
            let said = done.message.unwrap_err();
            assert!(said.contains("되돌릴 것이 없음"), "{said}");
            assert!(to.exists() && !from.exists() && !dir.join("src").exists());
        }
    }

    #[test]
    fn a_rename_undo_leaves_another_file_alone() {
        let t = tempfile::tempdir().unwrap();
        let (from, to) = (t.path().join("a"), t.path().join("b"));
        fs::write(&to, "x").unwrap();
        let mut marks = Marks::default();
        marks.note(&to);
        let op = UndoOp::Rename {
            from: from.clone(),
            to: to.clone(),
            marks,
        };
        let kept = op.clone();
        replace(&to);
        let done = UndoStack::apply(op);
        let said = done.message.unwrap_err();
        assert!(said.ends_with(": b"), "{said}");
        assert_eq!((from.exists(), done.retry), (false, None));
        // the file itself comes back, also when it was edited
        fs::rename(to.with_extension("old"), &to).unwrap();
        fs::write(&to, "edited in place").unwrap();
        assert!(UndoStack::apply(kept).message.is_ok());
        assert!(from.exists());
    }

    #[test]
    fn move_undo_moves_back() {
        let t = tempfile::tempdir().unwrap();
        let (o1, n1) = (t.path().join("o1"), t.path().join("n1"));
        let (o2, n2) = (t.path().join("o2"), t.path().join("n2"));
        fs::write(&n1, "1").unwrap();
        fs::write(&n2, "2").unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Move {
            pairs: vec![(o1.clone(), n1.clone()), (o2.clone(), n2.clone())],
            removed_dirs: vec![],
            marks: Marks::default(),
        });
        assert_eq!(u.undo().unwrap(), "되돌림: 이동 2개");
        assert!(o1.exists() && o2.exists() && !n1.exists() && !n2.exists());
    }

    #[test]
    fn move_undo_partial_failure_reports_error() {
        let t = tempfile::tempdir().unwrap();
        let (o1, n1) = (t.path().join("o1"), t.path().join("n1"));
        let (o2, n2) = (t.path().join("o2"), t.path().join("n2"));
        fs::write(&n1, "1").unwrap();
        fs::write(&n2, "2").unwrap();
        fs::write(&o2, "blocker").unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Move {
            pairs: vec![(o1.clone(), n1.clone()), (o2.clone(), n2.clone())],
            removed_dirs: vec![],
            marks: Marks::default(),
        });
        let e = u.undo().unwrap_err();
        assert!(e.contains("1/2"), "{e}");
        // Failed pair is kept on the stack so the user can retry.
        assert_eq!(u.len(), 1);
        assert_eq!(
            u.ops[0],
            UndoOp::Move {
                pairs: vec![(o2.clone(), n2.clone())],
                removed_dirs: vec![],
                marks: Marks::default(),
            }
        );
        assert!(o1.exists());
        assert_eq!(fs::read_to_string(&o2).unwrap(), "blocker");
        assert!(n2.exists());
    }

    /// A trash op that matches nothing (never applied in these tests).
    fn trash_op(i: usize) -> UndoOp {
        UndoOp::Trash {
            items: vec![TrashedItem {
                id: format!("none{i}").into(),
                path: PathBuf::from(format!("/nonexistent/hdir-undo-test/{i}")),
                time_deleted: i as i64,
            }],
        }
    }

    /// F8 on `paths` through the fake; the op the app would push.
    fn trash_files(store: &FakeTrash, paths: &[&Path]) -> UndoOp {
        let paths: Vec<PathBuf> = paths.iter().map(|p| p.to_path_buf()).collect();
        let t = crate::trash::delete_tracked(store, &paths);
        assert!(t.results.iter().all(|(_, r)| r.is_ok()));
        assert_eq!(t.lost, 0);
        UndoOp::Trash { items: t.undo }
    }

    fn items_of(op: &UndoOp) -> Vec<TrashedItem> {
        match op {
            UndoOp::Trash { items } => items.clone(),
            other => panic!("not a trash op: {other:?}"),
        }
    }

    #[test]
    fn undo_trash_restores_items_to_original_paths() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a.txt"), t.path().join("한글 b"));
        fs::write(&a, "A").unwrap();
        fs::create_dir(&b).unwrap();
        let op = trash_files(&store, &[&a, &b]);
        assert!(!a.exists() && !b.exists());
        let r = UndoStack::apply_with_store(op, &store);
        assert_eq!(r.message.unwrap(), "되돌림: 휴지통 복원 2개");
        assert!(r.retry.is_none());
        assert_eq!(fs::read_to_string(&a).unwrap(), "A");
        assert!(b.is_dir());
        assert_eq!(store.count(), 0);
    }

    #[test]
    fn undo_trash_leaves_an_older_item_with_the_same_path_alone() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.txt");
        fs::write(&a, "old").unwrap();
        store.delete(std::slice::from_ref(&a));
        fs::write(&a, "new").unwrap();
        let op = trash_files(&store, &[&a]);
        let r = UndoStack::apply_with_store(op, &store);
        assert!(r.message.is_ok(), "{:?}", r.message);
        assert_eq!(fs::read_to_string(&a).unwrap(), "new");
        assert_eq!(store.count(), 1, "the older item is untouched");
    }

    #[test]
    fn same_second_double_delete_of_one_path_restores_the_right_item() {
        for reverse in [false, true] {
            let store = FakeTrash::new();
            *store.fixed_time.lock().unwrap() = Some(1_700_000_000);
            store
                .reverse_list
                .store(reverse, std::sync::atomic::Ordering::SeqCst);
            let t = tempfile::tempdir().unwrap();
            let a = t.path().join("a.txt");
            fs::write(&a, "first").unwrap();
            let op1 = trash_files(&store, &[&a]);
            fs::write(&a, "second").unwrap();
            let op2 = trash_files(&store, &[&a]);
            let (i1, i2) = (items_of(&op1), items_of(&op2));
            assert_ne!(i1[0].id, i2[0].id);
            assert_eq!(i1[0].time_deleted, i2[0].time_deleted);
            let r = UndoStack::apply_with_store(op2, &store);
            assert!(r.message.is_ok(), "{:?}", r.message);
            assert_eq!(
                fs::read_to_string(&a).unwrap(),
                "second",
                "reverse={reverse}"
            );
            fs::remove_file(&a).unwrap();
            let r = UndoStack::apply_with_store(op1, &store);
            assert!(r.message.is_ok(), "{:?}", r.message);
            assert_eq!(
                fs::read_to_string(&a).unwrap(),
                "first",
                "reverse={reverse}"
            );
        }
    }

    #[test]
    fn undo_trash_refuses_a_reused_id_with_a_different_identity() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.txt");
        fs::write(&a, "A").unwrap();
        let mut items = items_of(&trash_files(&store, &[&a]));
        items[0].time_deleted += 1;
        let r = UndoStack::apply_with_store(
            UndoOp::Trash {
                items: items.clone(),
            },
            &store,
        );
        assert!(r.message.unwrap_err().contains("찾지 못함: 1개"));
        assert_eq!(r.retry, Some(UndoOp::Trash { items }));
        assert!(!a.exists(), "nothing restored");
    }

    #[test]
    fn undo_trash_collision_never_overwrites_and_keeps_item_for_retry() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a.txt"), t.path().join("b.txt"));
        fs::write(&a, "A").unwrap();
        fs::write(&b, "B").unwrap();
        let op = trash_files(&store, &[&a, &b]);
        fs::write(&b, "new b").unwrap();
        let r = UndoStack::apply_with_store(op, &store);
        let msg = r.message.unwrap_err();
        assert!(msg.contains("원래 위치에 같은 이름이 있어 건너뜀"), "{msg}");
        assert!(msg.contains("b.txt"), "{msg}");
        assert_eq!(fs::read_to_string(&a).unwrap(), "A");
        assert_eq!(fs::read_to_string(&b).unwrap(), "new b");
        let Some(retry @ UndoOp::Trash { .. }) = r.retry else {
            panic!("expected retry");
        };
        assert_eq!(items_of(&retry).len(), 1);
        assert_eq!(items_of(&retry)[0].path, b);
        // retry works once the blocker is gone
        fs::remove_file(&b).unwrap();
        let r = UndoStack::apply_with_store(retry, &store);
        assert!(r.message.is_ok() && r.retry.is_none());
        assert_eq!(fs::read_to_string(&b).unwrap(), "B");
    }

    #[test]
    fn undo_trash_item_gone_from_trash_is_reported_and_kept_for_retry() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a.txt"), t.path().join("b.txt"));
        fs::write(&a, "A").unwrap();
        fs::write(&b, "B").unwrap();
        let op = trash_files(&store, &[&a, &b]);
        let gone = store
            .list()
            .unwrap()
            .into_iter()
            .filter(|e| e.name() == "a.txt")
            .collect::<Vec<_>>();
        store.purge(&gone).unwrap();
        let r = UndoStack::apply_with_store(op, &store);
        let msg = r.message.unwrap_err();
        assert!(
            msg.contains("일부 항목을 휴지통에서 찾지 못함: 1개"),
            "{msg}"
        );
        assert_eq!(fs::read_to_string(&b).unwrap(), "B", "the rest is restored");
        let retry = r.retry.expect("missing item kept for retry");
        assert_eq!(items_of(&retry).len(), 1);
        assert_eq!(items_of(&retry)[0].path, a);
    }

    #[cfg(unix)]
    #[test]
    fn undo_trash_keeps_every_unrestored_item_for_retry() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let (ok, link) = (t.path().join("ok.txt"), t.path().join("link"));
        fs::write(&ok, "O").unwrap();
        std::os::unix::fs::symlink(t.path(), &link).unwrap();
        let op = trash_files(&store, &[&ok, &link]);
        let r = UndoStack::apply_with_store(op, &store);
        assert!(r.message.is_err());
        assert_eq!(fs::read_to_string(&ok).unwrap(), "O");
        let retry = r.retry.expect("the refused symlink stays for retry");
        let items = items_of(&retry);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, link);
    }

    #[test]
    fn undo_trash_listing_failure_keeps_the_whole_op_for_retry() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.txt");
        fs::write(&a, "A").unwrap();
        let op = trash_files(&store, &[&a]);
        *store.fail_list.lock().unwrap() = Some("busy".into());
        let r = UndoStack::apply_with_store(op.clone(), &store);
        assert!(r.message.unwrap_err().contains("busy"));
        assert_eq!(r.retry, Some(op.clone()));
        *store.fail_list.lock().unwrap() = None;
        let r = UndoStack::apply_with_store(op, &store);
        assert!(r.message.is_ok());
        assert_eq!(fs::read_to_string(&a).unwrap(), "A");
    }

    #[test]
    fn delete_tracked_without_listing_reports_lost_undo_info() {
        let store = FakeTrash::new();
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.txt");
        fs::write(&a, "A").unwrap();
        *store.fail_list.lock().unwrap() = Some("nope".into());
        let d = crate::trash::delete_tracked(&store, std::slice::from_ref(&a));
        assert!(d.results[0].1.is_ok() && d.undo.is_empty());
        assert_eq!(d.lost, 1);
    }

    #[test]
    fn undo_trash_on_mac_opens_the_os_trash_and_consumes_the_op() {
        use std::sync::atomic::Ordering;
        let store = FakeTrash::mac();
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a.txt");
        fs::write(&a, "A").unwrap();
        let op = trash_files(&store, &[&a]);
        let r = UndoStack::apply_with_store(op, &store);
        assert_eq!(
            r.message.unwrap(),
            "Finder 휴지통에서 '되돌려 놓기'로 복원하세요"
        );
        assert!(r.retry.is_none());
        assert_eq!(store.open_calls.load(Ordering::SeqCst), 1);
        assert!(store.restore_calls.lock().unwrap().is_empty());
        assert!(!a.exists(), "nothing restored by hdir");
    }

    #[test]
    fn cap_drops_oldest() {
        let mut u = UndoStack::default();
        for i in 0..60 {
            u.push(trash_op(i));
        }
        assert_eq!(u.len(), 50);
        assert_eq!(u.ops[0], trash_op(10));
    }

    #[test]
    fn undo_is_lifo_and_empty_errs() {
        let mut u = UndoStack::default();
        assert!(u.undo().is_err());
        let mk = |i: usize| UndoOp::Mkdir {
            path: PathBuf::from(format!("/nonexistent/hdir-undo-test/{i}")),
        };
        u.push(mk(1));
        u.push(mk(2));
        let _ = u.undo();
        assert_eq!(u.len(), 1);
        assert_eq!(u.ops[0], mk(1));
    }

    #[test]
    fn move_undo_recreates_removed_empty_dirs() {
        let t = tempfile::tempdir().unwrap();
        let gone = t.path().join("gone");
        let nested = t.path().join("a/b");
        let mut u = UndoStack::default();
        u.push(UndoOp::Move {
            pairs: vec![],
            removed_dirs: vec![gone.clone(), nested.clone()],
            marks: Marks::default(),
        });
        assert!(u.undo().is_ok());
        assert!(gone.is_dir() && nested.is_dir());
        assert!(u.is_empty());
    }

    #[test]
    fn english_undo_messages() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut u = UndoStack::default();
            assert_eq!(u.undo().unwrap_err(), "Nothing to undo");
            let t = tempfile::tempdir().unwrap();
            let d = t.path().join("새 폴더");
            std::fs::create_dir(&d).unwrap();
            u.push(UndoOp::Mkdir { path: d.clone() });
            assert_eq!(u.undo().unwrap(), "Undone: created folder 새 폴더");
            let (a, b) = (t.path().join("a"), t.path().join("b"));
            std::fs::write(&a, "").unwrap();
            std::fs::write(&b, "").unwrap();
            u.push(UndoOp::Rename {
                from: a.clone(),
                to: b.clone(),
                marks: Marks::default(),
            });
            let e = u.undo().unwrap_err();
            assert!(
                e.starts_with("Cannot undo: ") && e.ends_with("already exists"),
                "{e}"
            );
        });
    }

    #[test]
    fn alias202_undo_of_a_batch_rename_checks_the_renamed_name_itself() {
        // `a.txt` is there, `a.txt.` (the renamed item) is not
        let d = crate::testutil::AliasDir::new();
        d.file("a.txt", "A");
        let pairs = vec![("old".to_string(), "a.txt.".to_string())];
        let seen = std::cell::RefCell::new(Vec::new());
        let run = |_: &Path, ps: &[(String, String)]| {
            seen.borrow_mut().extend_from_slice(ps);
            Ok(())
        };
        let _ = undo_batch_rename_with(d.root().to_path_buf(), pairs, &Marks::default(), &run);
        assert!(
            seen.borrow().is_empty(),
            "put back the look-alike: {seen:?}"
        );
        d.file("a.txt.", "A-dot");
        let pairs = vec![("old".to_string(), "a.txt.".to_string())];
        let _ = undo_batch_rename_with(d.root().to_path_buf(), pairs, &Marks::default(), &run);
        assert_eq!(*seen.borrow(), [("a.txt.".to_string(), "old".to_string())]);
    }

    // ---- HDIR-166: permanent delete is not undoable ----

    #[test]
    fn a_permanent_delete_says_it_cannot_be_undone_and_changes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("still-here");
        fs::write(&f, "x").unwrap();
        let r = UndoStack::apply(UndoOp::PermanentDelete {
            count: 3,
            partial: 0,
        });
        let msg = r.message.unwrap_err();
        assert!(
            msg.contains("영구 삭제 3개") && msg.contains("되돌릴 수 없음"),
            "{msg}"
        );
        assert!(r.retry.is_none() && r.stranded.is_empty());
        assert!(f.exists());
        let en = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            UndoStack::apply(UndoOp::PermanentDelete {
                count: 1,
                partial: 0,
            })
            .message
            .unwrap_err()
        });
        assert!(en.contains("1") && en.contains("cannot be undone"), "{en}");
    }

    #[test]
    fn undo_after_a_permanent_delete_stops_there_and_the_older_op_waits() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("made");
        fs::create_dir(&d).unwrap();
        let mut u = UndoStack::default();
        u.push(UndoOp::Mkdir { path: d.clone() });
        u.push(UndoOp::PermanentDelete {
            count: 2,
            partial: 0,
        });
        assert!(u.undo().is_err(), "the first press only says it cannot");
        assert!(d.exists(), "the older operation was not undone by surprise");
        assert_eq!(u.len(), 1);
        assert!(u.undo().is_ok(), "the next press undoes it");
        assert!(!d.exists());
    }

    #[test]
    fn a_partly_deleted_folder_is_named_in_the_message() {
        let msg = UndoStack::apply(UndoOp::PermanentDelete {
            count: 0,
            partial: 2,
        })
        .message
        .unwrap_err();
        assert!(
            msg.contains("일부만 지워진 폴더 2개") && msg.contains("되돌릴 수 없음"),
            "{msg}"
        );
        let en = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            UndoStack::apply(UndoOp::PermanentDelete {
                count: 1,
                partial: 1,
            })
            .message
            .unwrap_err()
        });
        assert!(
            en.contains("partly") && en.contains("cannot be undone"),
            "{en}"
        );
    }

    #[test]
    fn a_batch_of_many_folders_goes_back_as_far_as_each_folder_can() {
        let t = tempfile::tempdir().unwrap();
        let at = |f: &str| t.path().join(f);
        for f in ["x/b", "x/c", "y/b", "y/a"] {
            fs::create_dir_all(at(f).parent().unwrap()).unwrap();
            fs::write(at(f), f).unwrap();
        }
        let group = |d: &str, p: &[(&str, &str)]| crate::rename::Group {
            dir: at(d),
            pairs: p
                .iter()
                .map(|(o, n)| (o.to_string(), n.to_string()))
                .collect(),
        };
        // x: a -> b and b -> c; y: a -> b, and a new `a` came since;
        // z is gone
        let op = UndoOp::BatchRenameIn {
            root: t.path().into(),
            groups: vec![
                group("y", &[("a", "b")]),
                group("x", &[("a", "b"), ("b", "c")]),
                group("z", &[("a", "b")]),
            ],
            marks: Default::default(),
        };
        assert_eq!(
            op.takes_away().1,
            [at("y/b"), at("x/b"), at("x/c"), at("z/b")]
        );
        let done = UndoStack::apply(op);
        let said = done.message.unwrap_err();
        let name = Path::new("y").join("a").to_string_lossy().into_owned();
        assert!(said.contains("(2/3)") && said.contains(&name), "{said}");
        assert_eq!(fs::read_to_string(at("x/a")).unwrap(), "x/b");
        assert_eq!(fs::read_to_string(at("x/b")).unwrap(), "x/c");
        assert_eq!(
            fs::read_to_string(at("y/a")).unwrap(),
            "y/a",
            "not replaced"
        );
        let back = [(at("x/b"), at("x/a")), (at("x/c"), at("x/b"))];
        assert_eq!(done.moved, back);
        assert!(done.retry.is_none() && done.stranded.is_empty());
    }

    #[test]
    fn a_folder_that_is_stuck_does_not_hide_what_came_of_the_others() {
        let t = tempfile::tempdir().unwrap();
        let group = |d: &str| {
            fs::create_dir(t.path().join(d)).unwrap();
            fs::write(t.path().join(d).join("b"), d).unwrap();
            crate::rename::Group {
                dir: t.path().join(d),
                pairs: vec![("a".into(), "b".into())],
            }
        };
        let groups = vec![group("x"), group("y"), group("z")];
        fs::write(t.path().join("z/a"), "taken").unwrap();
        let run = |dir: &Path, p: &[(String, String)]| match dir.ends_with("x") {
            true => Err(crate::rename::BatchError {
                message: "boom".into(),
                cause: "boom".into(),
                rolled_back: false,
                stranded: vec![("tmp".into(), "b".into())],
                moved: Vec::new(),
            }),
            false => crate::rename::apply(dir, p, false),
        };
        let done = undo_groups_with(t.path(), groups, &Marks::default(), &run);
        let said = done.message.unwrap_err();
        let at = |d: &str, n: &str| Path::new(d).join(n).to_string_lossy().into_owned();
        for part in [&at("x", ""), &at("z", "a"), "1개는 되돌림"] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert_eq!(done.stranded, [(at("x", "tmp"), at("x", "a"))]);
        assert!(t.path().join("y/a").exists());
    }
}
