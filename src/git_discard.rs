//! Discarding changes for the Git pane (HDIR-329, `docs/git.md` §5). git has
//! no copy of what is not staged: it goes to the trash first, and only then
//! does git write the file as it is in the index. What cannot go to the trash
//! is left as it is.
//!
//! Not by `git restore`: that runs the hooks of the repository, which may be
//! the very files it puts back. `checkout-index` with the hooks off runs none
//! (only filters, which are asked about), and leaves a file that is there
//! (measured with git 2.43 and 2.54).

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use crate::git::{self, Item, Section};
use crate::git_do::{Allowed, End, Order, Progress, Verb, Writer, locked, moved, name, not_done};
use crate::git_do::{refused, said_too_much};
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
    /// These could not go there, and are as they were: the first reason.
    pub kept: Option<(usize, String)>,
    /// These are in the trash, but git did not write them again.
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

fn args(repo: &Repo, paths: &[OsString]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
    args.extend(["-c", "core.hooksPath=/dev/null"].map(OsString::from));
    args.extend(["checkout-index", "-u", "--"].map(OsString::from));
    args.extend(paths.iter().cloned());
    args
}

impl Writer {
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
            if item.folder {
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
        if stop() {
            return Err(Trouble::Stopped);
        }
        // from here on something changes: no error may hide that
        let mut kept: Option<(usize, String)> = None;
        let mut trashed = 0;
        let mut left = Vec::new();
        if !there.is_empty() {
            for (path, result) in trash.delete(&there) {
                let still = path.symlink_metadata().is_ok();
                let why = match result {
                    Ok(()) if !still => {
                        trashed += 1;
                        continue;
                    }
                    Ok(()) => t("휴지통으로 옮겨지지 않음", "it did not go to the trash").into(),
                    Err(why) => why,
                };
                kept.get_or_insert((0, why)).0 += 1;
                left.push(path);
            }
        }
        again.retain(|(_, at)| !left.contains(at));
        let paths: Vec<OsString> = again.iter().map(|(path, _)| path.clone()).collect();
        let mut ill = None;
        for paths in chunks(&paths) {
            match self.run(&args(repo, paths), progress) {
                Ok(ran) if ran.code == Some(0) && !ran.stopped => {}
                Ok(ran) => ill = Some(not_done(&lock, ran, &commands)),
                Err(why) => ill = Some(End::Trouble(why.into())),
            }
            if ill.is_some() {
                break;
            }
        }
        let missing = again
            .iter()
            .filter(|(_, at)| at.symlink_metadata().is_err());
        let missing: Vec<String> = missing.map(|(path, _)| name(path)).collect();
        Ok(End::Discarded(Box::new(Discarded {
            items: order.items.len() - left.len() - missing.len(),
            trashed,
            kept,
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
    use crate::gitstat::testgit::git;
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
        let r = reader();
        let writer = Writer::alone(Duration::from_secs(20)).with_trash(Arc::clone(trash) as _);
        writer.carry_out(
            &r,
            &|stop| r.open(dir, &|_| true, stop),
            order,
            yes,
            &Progress::default(),
        )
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
        let mut order = order(d, &["a"]);
        order.items[0].0.section = Section::Staged;
        assert!(refusal(&order.items[0].0).unwrap().contains("먼저 t"));
        write(d, "new", "1\n");
        git(d, &["add", "-N", "new"]);
        let order = self::order(d, &["new"]);
        let trash = Arc::new(FakeTrash::new());
        assert!(why(carry(d, &trash, &order, &|_| true)).contains("git add -N"));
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
