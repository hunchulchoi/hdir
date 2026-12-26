//! Discarding changes for the Git pane (HDIR-329, `docs/git.md` §5). git has
//! no copy of what is not staged: it goes to the trash first, and only then
//! does git write the file as it is in the index. What cannot go to the trash
//! is left as it is.
//!
//! Not by `git restore`: that runs the hooks of the repository, which may be
//! the very files it puts back. `checkout-index` with the hooks off runs no
//! file of the hooks folder (filters, and the `hook.*` settings that newer
//! ones have, are asked about when they are the repository's), and leaves a
//! file that is there (measured with git 2.43 and 2.54).

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use crate::git::{self, Item, Section};
use crate::git_do::{Allowed, End, Order, Progress, Verb, Writer, locked, moved, name, not_done};
use crate::git_do::{Ran, refused, said_too_much};
use crate::git_run::{Reader, Repo, Stop, Trouble, WIDE};
use crate::git_stash::on_the_way;
use crate::git_write;
use crate::i18n::t;
use crate::platform::{os_bytes, os_from_bytes};

/// What goes when the changes are discarded, to ask about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// The files, those in untracked folders too.
    pub files: Vec<OsString>,
    /// Files in those folders that git ignores: they go with the folder.
    pub ignored: Vec<OsString>,
}

/// What came of it.
#[derive(Debug, PartialEq, Eq)]
pub struct Discarded {
    /// So many lines of the list are done.
    pub items: usize,
    /// So many files and folders are in the trash now.
    pub trashed: usize,
    /// So many of these were not found there when hdir looked.
    pub unseen: usize,
    /// These could not go there, and git did not write them: the first reason.
    pub kept: Option<(usize, String)>,
    /// So many more stay: the user cancelled.
    pub cut_off: usize,
    /// What to add when the Finder was cut off.
    pub box_note: String,
    /// The trash said that these did not go, but they are not where they
    /// were: the first reason. git writes them again.
    pub doubt: Option<(usize, String)>,
    /// git did not write these again, or was stopped while it did.
    pub missing: Vec<String>,
    pub ill: Option<End>,
}

impl Order {
    pub fn discard(items: Vec<(Item, Option<crate::git_do::Stamp>)>) -> Order {
        Order {
            items,
            ..Order::of(Verb::Discard)
        }
    }
}

/// Why hdir does not discard `item`.
pub fn refusal(item: &Item) -> Option<String> {
    let why = match item.section {
        _ if item.change.is_submodule() => t(
            "하위 저장소의 변경은 여기서 버리지 않습니다. 터미널에서 하세요",
            "Changes of a submodule are not discarded here. Use a terminal",
        ),
        Section::Conflict => t(
            "충돌한 파일은 버리지 않습니다: 먼저 충돌을 푸세요",
            "A file in conflict is not discarded: resolve it first",
        ),
        Section::Staged => t(
            "stage한 변경은 버리지 않습니다: 먼저 t로 stage에서 빼세요",
            "What is staged is not discarded: unstage it first (t)",
        ),
        // (the index has only its name)
        Section::Changed if item.change.letter == 'A' => t(
            "git add -N으로 이름만 넣은 파일입니다: 되돌릴 내용이 없어 버리지 않습니다",
            "Only the name of this file was added (git add -N): there is nothing to go back to",
        ),
        Section::Changed | Section::Untracked => return None,
    };
    Some(why.into())
}

/// `path` without the `/` that git puts behind a folder.
fn bare(path: &OsStr) -> OsString {
    let bytes = os_bytes(path);
    os_from_bytes(bytes.strip_suffix(b"/").unwrap_or(&bytes).to_vec())
}

/// The files that `args` asks for.
fn files(reader: &Reader, args: &[OsString], stop: Stop) -> Result<Vec<OsString>, Trouble> {
    let done = reader.ok(args, WIDE, stop)?;
    if done.truncated {
        return Err(Trouble::Failed(said_too_much()));
    }
    let names = done.out.split(|b| *b == 0).filter(|f| !f.is_empty());
    Ok(names.map(|f| os_from_bytes(f.to_vec())).collect())
}

/// Names for one command line, which has a limit (on Windows 32,767
/// characters).
fn chunks(paths: &[OsString]) -> Vec<&[OsString]> {
    const MOST: usize = 16_000;
    let (mut all, mut from, mut size) = (Vec::new(), 0, 0);
    for (i, path) in paths.iter().enumerate() {
        let len = path.len() + 3;
        if size + len > MOST && i > from {
            all.push(&paths[from..i]);
            (from, size) = (i, 0);
        }
        size += len;
    }
    if from < paths.len() {
        all.push(&paths[from..]);
    }
    all
}

/// Without it a file that a sparse checkout leaves out, but that was there,
/// does not come back, and is in no list then (measured).
const SPARSE: &str = "--ignore-skip-worktree-bits";

/// With no `paths` git does nothing: does it know the options?
fn args(repo: &Repo, sparse: bool, paths: &[OsString]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
    args.extend(["-c", "core.hooksPath=/dev/null"].map(OsString::from));
    args.extend(["checkout-index", "-u"].map(OsString::from));
    args.extend(sparse.then(|| SPARSE.into()));
    args.push("--".into());
    args.extend(paths.iter().cloned());
    args
}

/// What to give git again after it failed for `paths`, the last list first.
/// The first one that is still gone may be the bad one, or a good one that
/// git did not come to: alone it tells. (The lists get shorter: this ends.)
fn again(paths: Vec<OsString>, gone: impl Fn(&OsString) -> bool) -> Vec<Vec<OsString>> {
    if paths.len() < 2 {
        return Vec::new();
    }
    let mut first: Vec<OsString> = paths.into_iter().filter(gone).collect();
    let others = first.split_off(first.len().min(1));
    let lists = [others, first].into_iter();
    lists.filter(|list| !list.is_empty()).collect()
}

impl Writer {
    /// Have git write `paths`, which are not there. One that it cannot write
    /// may end it before the others (measured; which are left out depends on
    /// the version and on why): these are tried again.
    /// Also those that it may have written only in part.
    fn put_back(
        &self,
        (repo, sparse): (&Repo, bool),
        paths: Vec<OsString>,
        end_of: impl Fn(Ran) -> End,
        progress: &Progress,
    ) -> (Vec<OsString>, Option<End>) {
        let gone = |path: &OsString| {
            let at = git::on_disk(&repo.top, path);
            at.is_some_and(|at| at.symlink_metadata().is_err())
        };
        let mut left: Vec<Vec<OsString>> = chunks(&paths).into_iter().map(<[_]>::to_vec).collect();
        left.reverse();
        let (mut ill, mut waits) = (None, 10);
        while let Some(paths) = left.pop() {
            let ran = match self.run(&args(repo, sparse, &paths), progress) {
                Ok(ran) if ran.code == Some(0) && !ran.stopped => continue,
                Ok(ran) => ran,
                Err(why) => return (Vec::new(), Some(End::Trouble(why.into()))),
            };
            if ran.stopped {
                // (it may have been done when the stop came)
                let part = if ran.code == Some(0) {
                    Vec::new()
                } else {
                    paths
                };
                return (part, Some(end_of(ran)));
            }
            let end = end_of(ran);
            if matches!(end, End::Locked(..)) {
                // an editor that looks at the repository has it for a moment
                if waits == 0 || progress.stop.load(Ordering::SeqCst) {
                    return (Vec::new(), Some(end));
                }
                waits -= 1;
                std::thread::sleep(std::time::Duration::from_millis(200));
                left.push(paths);
                continue;
            }
            ill.get_or_insert(end);
            left.extend(again(paths, gone));
        }
        (Vec::new(), ill)
    }

    pub(crate) fn try_discard(
        &self,
        reader: &Reader,
        repo: &Repo,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        let Some(trash) = &self.trash else {
            return Ok(End::Refused(
                t(
                    "휴지통을 쓸 수 없어 버리지 않음",
                    "Not discarded: no trash here",
                )
                .into(),
            ));
        };
        if crate::platform::on_another_computer(&repo.top) {
            return Ok(End::Refused(
                t(
                    "네트워크 드라이브에는 휴지통이 없어 버리지 않습니다. 터미널에서 하세요",
                    "A network drive has no trash, so nothing is discarded there. Use a terminal",
                )
                .into(),
            ));
        }
        let (status, _) = reader.status(repo, stop)?;
        let gone = moved(order, &status, &repo.top);
        if !gone.is_empty() {
            return Ok(End::Moved(gone));
        }
        if let Some(why) = refused(order, &status, &repo.top) {
            return Ok(End::Refused(why));
        }
        let mut plan = Plan::default();
        // where each is, and those that git writes again
        let (mut there, mut again) = (Vec::<PathBuf>::new(), Vec::new());
        for (item, _) in &order.items {
            let path = bare(&item.change.path);
            // (through a link it would be a file somewhere else)
            let link = on_the_way(&repo.top, &os_bytes(&path), |_| false);
            let at = git::on_disk(&repo.top, &path).filter(|_| link.is_none());
            let Some(at) = at else {
                return Ok(End::Refused(crate::tr!(
                    "{}에 가는 길에 폴더가 아닌 것이 있어 버리지 않습니다. 터미널에서 하세요",
                    "Something on the way to {} is no folder, so it is not discarded. Use a terminal",
                    name(&path)
                )));
            };
            // (the trash would take the look-alike)
            if let Err(why) = crate::platform::plain_only(&at) {
                return Ok(End::Refused(why));
            }
            // (a junction is a folder for git, but only the link goes)
            let is_link = at.symlink_metadata().is_ok_and(|m| m.is_symlink());
            if item.folder && !is_link {
                let new = files(reader, &reader.untracked_args(repo, &path), stop)?;
                let ignored = files(reader, &reader.ignored_args(repo, &path), stop)?;
                let inner = new.iter().chain(&ignored);
                if let Some(inner) = inner.clone().find(|f| os_bytes(f).ends_with(b"/")) {
                    return Ok(End::Refused(crate::tr!(
                        "{}은(는) 다른 git 저장소입니다. 여기서 버리지 않습니다",
                        "{} is a git repository of its own, and is not discarded here",
                        name(inner)
                    )));
                }
                if new.is_empty() {
                    return Ok(End::Moved(vec![name(&path)]));
                }
                plan.files.extend(new);
                plan.ignored.extend(ignored);
            } else {
                plan.files.push(path.clone());
            }
            if at.symlink_metadata().is_ok() {
                there.push(at.clone());
            }
            if item.section == Section::Changed {
                again.push((path, at));
            }
        }
        // (not what was asked about: ask again)
        if order.discard.as_ref() != Some(&plan) {
            return Ok(End::AskDiscard(Box::new(plan)));
        }
        let (consent, commands) = git_write::judge_without_hooks(reader, repo, stop)?;
        if let Some(consent) = consent
            && !again.is_empty()
            && !allowed(&consent.seal)
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let lock = repo.own.join("index.lock");
        if let Some(end) = locked(&lock).filter(|_| !again.is_empty()) {
            return Ok(end);
        }
        let mut sparse = true;
        if !again.is_empty() {
            // before anything goes: does this git do it at all?
            let mut ran = self.run(&args(repo, sparse, &[]), progress)?;
            if ran.code == Some(129) {
                sparse = false;
                ran = self.run(&args(repo, sparse, &[]), progress)?;
            }
            if ran.code != Some(0) || ran.stopped {
                return Ok(not_done(&lock, ran, &commands));
            }
        }
        if stop() {
            return Err(Trouble::Stopped);
        }
        // from here on something changes: no error may hide that
        let (mut kept, mut doubt) = (None::<(usize, String)>, None::<(usize, String)>);
        let (mut trashed, mut cut_off) = (0, 0);
        let mut left = Vec::new();
        let (mut part, mut ill) = (Vec::new(), None);
        let went = crate::trash::delete_tracked_by(&**trash, || {
            let mut went = match there.is_empty() {
                true => Vec::new(),
                false => trash.delete_watched(&there, &mut Default::default(), &progress.finder),
            };
            for (path, result) in &mut went {
                if result.is_ok() && path.symlink_metadata().is_ok() {
                    *result = Err(t(
                        "휴지통으로 옮긴 뒤에도 그 자리에 있음",
                        "it is still there after the move to the trash",
                    )
                    .into());
                }
                let away = path.symlink_metadata();
                let away = away.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                match result {
                    Ok(()) => trashed += 1,
                    // (the error came after the move)
                    Err(why) if away => {
                        doubt.get_or_insert_with(|| (0, why.clone())).0 += 1;
                    }
                    Err(why) => {
                        if why == crate::trash::finder_cancelled_msg() {
                            cut_off += 1;
                        } else {
                            kept.get_or_insert_with(|| (0, why.clone())).0 += 1;
                        }
                        left.push(path.clone());
                    }
                }
            }
            again.retain(|(_, at)| !left.contains(at));
            // (a stop until now was too late: the files are to come back.
            // From here on one ends a filter that hangs)
            if !progress.kill.load(Ordering::SeqCst) {
                progress.stop.store(false, Ordering::SeqCst);
            }
            let paths: Vec<OsString> = again.iter().map(|(path, _)| path.clone()).collect();
            let end_of = |ran| not_done(&lock, ran, &commands);
            // (before the trash is read again, which takes long for a full one)
            (part, ill) = self.put_back((repo, sparse), paths, end_of, progress);
            went
        });
        let missing = again
            .iter()
            .filter(|(path, at)| part.contains(path) || at.symlink_metadata().is_err());
        let missing: Vec<String> = missing.map(|(path, _)| name(path)).collect();
        Ok(End::Discarded(Box::new(Discarded {
            items: order.items.len() - left.len() - missing.len(),
            trashed,
            unseen: went.lost,
            kept,
            cut_off,
            box_note: progress.finder.box_note(),
            doubt,
            missing,
            ill,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_do::Stamp;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::git_trust::Seal;
    use crate::gitstat::testgit::{alone, git};
    use crate::trash::TrashBackend;
    use crate::trash::fake::FakeTrash;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    const NEVER: Stop = &|| false;

    /// `a`, `b` and `d/x` are `1` in the only commit.
    fn one() -> Option<tempfile::TempDir> {
        let tmp = repo()?;
        for name in ["a", "b", "d/x"] {
            write(tmp.path(), name, "1\n");
        }
        commit_all(tmp.path(), "one");
        Some(tmp)
    }

    /// All that is changed or not tracked, or only `names`.
    fn order(dir: &Path, names: &[&str]) -> Order {
        let r = reader();
        let repo = r.open(dir, &|_| true, NEVER).unwrap();
        let (status, _) = r.status(&repo, NEVER).unwrap();
        let of = |i: &Item| matches!(i.section, Section::Changed | Section::Untracked);
        let items = status.items.into_iter().filter(of);
        let items = items.filter(|i| {
            names.is_empty() || names.contains(&&*bare(&i.change.path).to_string_lossy())
        });
        Order::discard(
            items
                .map(|i| {
                    let stamp = Stamp::of(&repo.top, &i.change.path);
                    (i, stamp)
                })
                .collect(),
        )
    }

    fn carry(
        dir: &Path,
        trash: &Arc<FakeTrash>,
        order: &Order,
        yes: &dyn Fn(&Seal) -> bool,
    ) -> End {
        carry_to(
            dir,
            Arc::clone(trash) as _,
            order,
            yes,
            &Progress::default(),
        )
    }

    fn carry_to(
        dir: &Path,
        trash: Arc<dyn TrashBackend>,
        order: &Order,
        yes: &dyn Fn(&Seal) -> bool,
        progress: &Progress,
    ) -> End {
        let r = reader();
        let writer = Writer::alone(Duration::from_secs(20)).with_trash(trash);
        writer.carry_out(
            &r,
            &|stop| r.open(dir, &|_| true, stop),
            order,
            yes,
            progress,
        )
    }

    type Delete = Box<dyn Fn(&[PathBuf]) + Send + Sync>;

    /// A trash that says the same of all, whatever it did.
    struct Says(Delete, Result<(), String>);

    impl TrashBackend for Says {
        fn delete(&self, paths: &[PathBuf]) -> Vec<(PathBuf, Result<(), String>)> {
            (self.0)(paths);
            paths.iter().map(|p| (p.clone(), self.1.clone())).collect()
        }
        fn list(&self) -> Result<Vec<crate::trash::TrashEntry>, String> {
            Ok(Vec::new())
        }
        fn restore(&self, _: &[crate::trash::TrashEntry]) -> crate::trash::RestoreResult {
            unreachable!()
        }
        fn purge(&self, _: &[crate::trash::TrashEntry]) -> Result<(), String> {
            unreachable!()
        }
        fn open_os_trash(&self) -> Result<(), String> {
            unreachable!()
        }
        fn supports_view(&self) -> bool {
            true
        }
    }

    /// Discard `a` with one that says all went well.
    fn with_trash(dir: &Path, progress: &Progress, delete: Delete) -> Discarded {
        with_answer(dir, progress, Says(delete, Ok(())))
    }

    fn with_answer(dir: &Path, progress: &Progress, trash: Says) -> Discarded {
        let mut order = order(dir, &["a"]);
        let trash = Arc::new(trash);
        let go = |order: &Order| carry_to(dir, Arc::clone(&trash) as _, order, &|_| true, progress);
        order.discard = Some(asked(go(&order)));
        match go(&order) {
            End::Discarded(done) => *done,
            end => panic!("{end:?}"),
        }
    }

    #[test]
    fn a_trash_is_not_believed() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "mine\n");
        // nothing went
        let done = with_trash(d, &Progress::default(), Box::new(|_| {}));
        assert_eq!((done.trashed, done.kept.map(|k| k.0)), (0, Some(1)));
        assert_eq!(read(d, "a"), "mine");
        // it is gone, but not in the trash: that is not said
        let gone = |paths: &[PathBuf]| paths.iter().for_each(|p| std::fs::remove_file(p).unwrap());
        let done = with_trash(d, &Progress::default(), Box::new(gone));
        assert_eq!((done.trashed, done.unseen), (1, 1));
        assert_eq!(read(d, "a"), "1");
    }

    /// The move was done, and an error came after it.
    #[test]
    fn a_file_that_went_with_an_error_comes_back_and_is_told() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "mine\n");
        let gone = |paths: &[PathBuf]| paths.iter().for_each(|p| std::fs::remove_file(p).unwrap());
        let trash = Says(Box::new(gone), Err("late".into()));
        let done = with_answer(d, &Progress::default(), trash);
        assert_eq!(done.doubt, Some((1, "late".into())));
        assert_eq!((done.items, done.trashed, &done.kept), (1, 0, &None));
        assert!(done.missing.is_empty() && done.ill.is_none(), "{done:?}");
        assert_eq!(read(d, "a"), "1");
        // and one that did not go stays as it is
        write(d, "a", "mine\n");
        let trash = Says(Box::new(|_| {}), Err("no".into()));
        let done = with_answer(d, &Progress::default(), trash);
        assert_eq!((done.doubt, done.kept), (None, Some((1, "no".into()))));
        assert_eq!(read(d, "a"), "mine");
        // the user's own cancel is no error
        let trash = Says(
            Box::new(|_| {}),
            Err(crate::trash::finder_cancelled_msg().into()),
        );
        let done = with_answer(d, &Progress::default(), trash);
        assert_eq!((done.items, done.cut_off, &done.kept), (0, 1, &None));
        assert_eq!(done.box_note, "");
        assert_eq!(read(d, "a"), "mine");
    }

    /// Asked to stop while the files go to the trash: they come back.
    #[test]
    fn a_stop_during_the_move_leaves_no_file_out() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "mine\n");
        let progress = Arc::new(Progress::default());
        let asked = Arc::clone(&progress);
        let done = with_trash(
            d,
            &progress,
            Box::new(move |paths| {
                asked.stop.store(true, Ordering::SeqCst);
                std::fs::remove_file(&paths[0]).unwrap();
            }),
        );
        assert!(done.missing.is_empty() && done.ill.is_none(), "{done:?}");
        assert_eq!(read(d, "a"), "1");
    }

    /// Each version of git leaves out others when it cannot write one: all
    /// after it, none, or all of the list.
    #[test]
    fn no_good_file_is_given_up_with_a_bad_one() {
        let names = |s: &str| -> Vec<OsString> { s.split(' ').map(OsString::from).collect() };
        for bad in ["b", "a", "d", "a b", "c d", "a b c d"] {
            for ends in ["at the bad one", "after the others", "before all"] {
                let bad = names(bad);
                let mut there: Vec<OsString> = Vec::new();
                let (mut left, mut runs) = (vec![names("a b c d")], 0);
                while let Some(list) = left.pop() {
                    runs += 1;
                    assert!(runs < 10, "it does not end");
                    let is_bad = |p: &&OsString| bad.contains(*p);
                    if !list.iter().any(|p| is_bad(&p)) {
                        there.extend(list);
                        continue;
                    }
                    match ends {
                        "at the bad one" => {
                            there.extend(list.iter().take_while(|p| !is_bad(p)).cloned())
                        }
                        "after the others" => {
                            there.extend(list.iter().filter(|p| !is_bad(p)).cloned())
                        }
                        _ => {}
                    }
                    left.extend(again(list, |p| !there.contains(p)));
                }
                there.sort();
                let mut good = names("a b c d");
                good.retain(|p| !bad.contains(p));
                assert_eq!(there, good, "{bad:?}, git ends {ends}");
            }
        }
    }

    /// git gives up when a filter fails for one file.
    #[test]
    fn the_files_after_a_bad_one_come_back() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, ".git/info/attributes", "a filter=f\nc? filter=f\n");
        for name in ["c1", "c2", "z"] {
            write(d, name, "1\n");
        }
        commit_all(d, "more");
        for name in ["a", "b", "c1", "c2", "d/x", "z"] {
            write(d, name, "mine\n");
        }
        let order = order(d, &[]);
        git(d, &["config", "filter.f.smudge", "false"]);
        git(d, &["config", "filter.f.required", "true"]);
        let done = agree(d, &Arc::new(FakeTrash::new()), order);
        assert_eq!(
            (done.items, &done.missing[..]),
            (3, &["a", "c1", "c2"].map(String::from)[..])
        );
        assert_eq!(read(d, "z"), "1");
        assert!(matches!(done.ill, Some(End::Failed { .. })));
        assert_eq!((read(d, "b"), read(d, "d/x")), ("1".into(), "1".into()));
    }

    #[test]
    fn a_file_that_a_sparse_checkout_leaves_out_comes_back() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        git(d, &["sparse-checkout", "set", "--no-cone", "a", "b"]);
        write(d, "d/x", "mine\n");
        let order = order(d, &["d/x"]);
        // (git before 2.36 does not tell of such a file, and has no option
        // to write it)
        if order.items.is_empty() {
            let mut old = std::process::Command::new("git");
            old.envs(alone()).current_dir(d);
            old.args(["checkout-index", "--ignore-skip-worktree-bits", "--"]);
            assert_eq!(old.output().unwrap().status.code(), Some(129));
            return;
        }
        let done = agree(d, &Arc::new(FakeTrash::new()), order);
        assert!(done.missing.is_empty() && done.ill.is_none(), "{done:?}");
        assert_eq!(read(d, "d/x"), "1");
    }

    /// Windows reads `a.` as `a`, which git has.
    #[cfg(windows)]
    #[test]
    fn a_name_that_windows_misreads_is_not_discarded() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        let exact = std::fs::canonicalize(d).unwrap();
        let mut name = exact.into_os_string();
        name.push("\\a.");
        std::fs::write(&name, "other").unwrap();
        let order = order(d, &["a."]);
        assert_eq!(order.items.len(), 1);
        let trash = Arc::new(FakeTrash::new());
        let end = carry(d, &trash, &order, &|_| true);
        assert!(matches!(end, End::Refused(_) | End::Moved(_)), "{end:?}");
        assert_eq!(read(d, "a"), "1");
        // (nothing else can remove the folder)
        std::fs::remove_file(&name).unwrap();
    }

    /// Only the junction goes, and only that is named.
    #[cfg(windows)]
    #[test]
    fn what_a_junction_leads_to_stays() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        let away = tempfile::tempdir().unwrap();
        write(away.path(), "t", "mine\n");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&d.join("jj"), away.path()])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let order = order(d, &["jj"]);
        assert_eq!(order.items.len(), 1);
        let trash = Arc::new(FakeTrash::new());
        let plan = asked(carry(d, &trash, &order, &|_| true));
        assert_eq!(plan.files, [OsString::from("jj")]);
        agree(d, &trash, order);
        assert_eq!(read(away.path(), "t"), "mine");
        assert!(d.join("jj").symlink_metadata().is_err());
    }

    /// Say yes to what it asks.
    fn agree(dir: &Path, trash: &Arc<FakeTrash>, mut order: Order) -> Discarded {
        order.discard = Some(asked(carry(dir, trash, &order, &|_| true)));
        match carry(dir, trash, &order, &|_| true) {
            End::Discarded(done) => *done,
            end => panic!("{end:?}"),
        }
    }

    fn asked(end: End) -> Plan {
        match end {
            End::AskDiscard(plan) => *plan,
            end => panic!("{end:?}"),
        }
    }

    fn why(end: End) -> String {
        match end {
            End::Refused(why) => why,
            end => panic!("{end:?}"),
        }
    }

    fn read(dir: &Path, name: &str) -> String {
        let text = std::fs::read_to_string(dir.join(name)).unwrap_or_default();
        text.trim().into()
    }

    #[test]
    fn a_change_goes_to_the_trash_and_the_file_comes_back() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "staged\n");
        git(d, &["add", "a"]);
        write(d, "a", "mine\n");
        write(d, "b", "other\n");
        std::fs::remove_file(d.join("d/x")).unwrap();
        let trash = Arc::new(FakeTrash::new());
        let order = order(d, &["a", "d/x"]);
        assert_eq!(asked(carry(d, &trash, &order, &|_| true)).files.len(), 2);
        // nothing before the yes
        assert_eq!(
            (read(d, "a"), trash.trashed.lock().unwrap().len()),
            ("mine".into(), 0)
        );
        let done = agree(d, &trash, order);
        assert_eq!((done.items, done.trashed), (2, 1), "{done:?}");
        assert!(done.kept.is_none() && done.missing.is_empty() && done.ill.is_none());
        // as it was staged, not as in the commit
        assert_eq!(
            (read(d, "a"), read(d, "b"), read(d, "d/x")),
            ("staged".into(), "other".into(), "1".into())
        );
    }

    #[test]
    fn an_untracked_folder_goes_with_what_git_ignores_in_it() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, ".git/info/exclude", ".env\n");
        write(d, "new/k", "1\n");
        write(d, "new/.env", "1\n");
        write(d, "f", "1\n");
        let trash = Arc::new(FakeTrash::new());
        let order = order(d, &[]);
        let plan = asked(carry(d, &trash, &order, &|_| true));
        assert_eq!(plan.ignored, [OsString::from("new/.env")]);
        assert_eq!(plan.files.len(), 2);
        let done = agree(d, &trash, order);
        assert_eq!((done.items, done.trashed), (2, 2));
        assert!(!d.join("new").exists() && !d.join("f").exists());
    }

    /// Another file since the question: it is asked again.
    #[test]
    fn what_was_not_asked_about_does_not_go() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "new/k", "1\n");
        let trash = Arc::new(FakeTrash::new());
        let mut first = order(d, &[]);
        first.discard = Some(asked(carry(d, &trash, &first, &|_| true)));
        write(d, "new/deep/more", "1\n");
        let end = carry(d, &trash, &first, &|_| true);
        assert!(matches!(end, End::AskDiscard(_) | End::Moved(_)), "{end:?}");
        assert!(trash.trashed.lock().unwrap().is_empty());
        // a file that changed since the list was read
        write(d, "a", "22\n");
        let old = order(d, &["a"]);
        write(d, "a", "longer\n");
        assert!(matches!(carry(d, &trash, &old, &|_| true), End::Moved(_)));
    }

    #[test]
    fn without_the_trash_nothing_is_discarded() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "mine\n");
        write(d, "b", "mine too\n");
        let trash = Arc::new(FakeTrash::new());
        let r = reader();
        let top = r.open(d, &|_| true, NEVER).unwrap().top;
        let at = git::on_disk(&top, OsStr::new("a")).unwrap();
        trash.fail_paths.lock().unwrap().insert(at, "full".into());
        let done = agree(d, &trash, order(d, &[]));
        assert_eq!(done.kept, Some((1, "full".into())));
        assert_eq!((done.items, done.trashed), (1, 1));
        assert_eq!((read(d, "a"), read(d, "b")), ("mine".into(), "1".into()));
    }

    #[test]
    fn what_is_staged_is_not_discarded() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "22\n");
        git(d, &["add", "a"]);
        write(d, "a", "mine\n");
        // staged and changed again: two lines, and only the change goes
        let r = reader();
        let repo = r.open(d, &|_| true, NEVER).unwrap();
        let (status, _) = r.status(&repo, NEVER).unwrap();
        let of = |section| status.items.iter().find(|i| i.section == section);
        assert!(refusal(of(Section::Changed).unwrap()).is_none());
        let staged = of(Section::Staged).unwrap().clone();
        assert!(refusal(&staged).unwrap().contains("먼저 t"));
        let stamp = Stamp::of(&repo.top, &staged.change.path);
        let trash = Arc::new(FakeTrash::new());
        let end = carry(d, &trash, &Order::discard(vec![(staged, stamp)]), &|_| true);
        assert!(why(end).contains("먼저 t"));
        assert_eq!(read(d, "a"), "mine");
        write(d, "new", "1\n");
        git(d, &["add", "-N", "new"]);
        let order = order(d, &["new"]);
        assert!(why(carry(d, &trash, &order, &|_| true)).contains("git add -N"));
    }

    /// git tells of the file only (measured), and not of what is there now.
    #[test]
    fn a_folder_in_the_place_of_a_file_is_not_discarded() {
        for (name, ignored) in [("a/u", false), ("a/u", true), ("a/", false)] {
            let Some(tmp) = one() else { return };
            let d = tmp.path();
            if ignored {
                write(d, ".git/info/exclude", "u\n");
            }
            std::fs::remove_file(d.join("a")).unwrap();
            std::fs::create_dir(d.join("a")).unwrap();
            if !name.ends_with('/') {
                write(d, name, "mine\n");
            }
            let trash = Arc::new(FakeTrash::new());
            for names in [&["a"][..], &[]] {
                let order = order(d, names);
                assert!(!order.items.is_empty());
                let end = carry(d, &trash, &order, &|_| true);
                assert!(why(end).contains("서로 바뀌었습니다"), "{name}");
            }
            assert!(d.join("a").is_dir() && trash.trashed.lock().unwrap().is_empty());
        }
    }

    /// The file put back is a hook of the repository: no hook runs.
    #[cfg(unix)]
    #[test]
    fn a_hook_that_comes_back_does_not_run() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        let make = |text: &str| {
            for name in ["post-checkout", "post-index-change"] {
                let file = format!("hk/{name}");
                write(d, &file, &format!("#!/bin/sh\n{text}\n"));
                let run = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                std::fs::set_permissions(d.join(file), run).unwrap();
            }
        };
        make("echo x > .git/ran");
        commit_all(d, "hooks");
        git(d, &["config", "core.hooksPath", "hk"]);
        make("exit 0");
        write(d, "a", "22\n");
        let _ = std::fs::remove_file(d.join(".git/ran"));
        let trash = Arc::new(FakeTrash::new());
        let mut order = order(d, &[]);
        order.discard = Some(asked(carry(d, &trash, &order, &|_| false)));
        // (nor is there anything to ask about)
        let end = carry(d, &trash, &order, &|_| false);
        let End::Discarded(done) = end else {
            panic!("{end:?}")
        };
        assert_eq!(done.items, 3, "{done:?}");
        assert!(read(d, "hk/post-checkout").contains(".git/ran"));
        assert!(!d.join(".git/ran").exists());
        // the bait works
        write(d, "a", "22\n");
        git(d, &["restore", "a"]);
        assert!(d.join(".git/ran").exists());
    }

    #[test]
    fn a_filter_is_asked_about_before_anything_goes() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, ".git/info/attributes", "a filter=f\n");
        write(d, "a", "22\n");
        write(d, "new", "1\n");
        let trash = Arc::new(FakeTrash::new());
        let (mut both, mut new) = (order(d, &[]), order(d, &["new"]));
        git(d, &["config", "filter.f.smudge", "false"]);
        git(d, &["config", "filter.f.required", "true"]);
        both.discard = Some(asked(carry(d, &trash, &both, &|_| false)));
        assert!(matches!(
            carry(d, &trash, &both, &|_| false),
            End::AskRun(_)
        ));
        assert!(trash.trashed.lock().unwrap().is_empty());
        // it cannot write the file: what is in the trash is told
        let End::Discarded(done) = carry(d, &trash, &both, &|_| true) else {
            panic!()
        };
        assert_eq!((done.trashed, done.missing), (2, vec!["a".to_string()]));
        assert!(done.ill.is_some());
        // git writes nothing for a file that is only new
        write(d, "new", "1\n");
        new.items = order(d, &["new"]).items;
        new.discard = Some(asked(carry(d, &trash, &new, &|_| false)));
        assert!(matches!(
            carry(d, &trash, &new, &|_| false),
            End::Discarded(_)
        ));
    }

    /// `d` is a link now: `d/x` is a file somewhere else.
    #[cfg(unix)]
    #[test]
    fn nothing_goes_by_way_of_a_link() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, ".git/info/exclude", "out\nd\n");
        write(d, "out/x", "mine\n");
        std::fs::remove_dir_all(d.join("d")).unwrap();
        std::os::unix::fs::symlink("out", d.join("d")).unwrap();
        let trash = Arc::new(FakeTrash::new());
        let end = carry(d, &trash, &order(d, &["d/x"]), &|_| true);
        assert!(why(end).contains("d/x"));
        assert_eq!(read(d, "out/x"), "mine");
    }

    #[test]
    fn a_repository_inside_is_not_discarded() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "new/in/z", "1\n");
        git(&d.join("new/in"), &["init", "-q", "-b", "main"]);
        commit_all(&d.join("new/in"), "inner");
        let trash = Arc::new(FakeTrash::new());
        let end = carry(d, &trash, &order(d, &[]), &|_| true);
        assert!(why(end).contains("다른 git 저장소"));
        assert!(d.join("new/in/z").exists());
    }

    #[test]
    fn long_lists_are_cut_for_the_command_line() {
        let paths: Vec<OsString> = (0..1000).map(|i| format!("{i:0>50}").into()).collect();
        let all = chunks(&paths);
        assert!(all.len() > 2 && all.iter().all(|c| !c.is_empty() && c.len() < 400));
        assert_eq!(all.concat(), paths);
        assert!(chunks(&[]).is_empty());
    }
}
