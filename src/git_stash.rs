//! The stashes for the Git pane (HDIR-329, `docs/git.md` §5): put the
//! changes away, take them out again, drop one. The list belongs to all work
//! trees, and the places in it move: a stash is told by its commit.

use std::ffi::OsString;

use crate::git::{self, Oid, Section, Stash};
use crate::git_do::{Allowed, End, Order, Progress, Verb, Writer, locked, not_done};
use crate::git_run::{Doing, PLAIN, Reader, Repo, Stop, Trouble, WIDE};
use crate::git_switch::{ENGLISH, at, judge};
use crate::i18n::t;

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    Push {
        /// Empty: git writes its own.
        message: String,
        /// The files that are not tracked go too.
        untracked: bool,
    },
    /// Put the changes of this one back, and drop it when all went well.
    Take(Stash),
    Drop(Stash),
}

/// The list, or the files, are others now.
#[derive(Debug, PartialEq, Eq)]
pub struct Stashed {
    /// The stash it was about.
    pub oid: Oid,
    /// Files with a conflict since it was taken out.
    pub conflicts: usize,
    /// It was taken out, and is in the list all the same.
    pub kept: bool,
    /// Not all is well: git failed on the way, was stopped, or told of a
    /// file that it could not write.
    pub ill: Option<End>,
}

impl Order {
    pub fn stash(act: Act) -> Order {
        Order {
            stash: Some(act),
            ..Order::of(Verb::Stash)
        }
    }
}

fn refused(why: &str) -> End {
    End::Refused(why.into())
}

fn args(repo: &Repo, words: &[&str]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into(), "stash".into()];
    args.extend(words.iter().map(OsString::from));
    args
}

/// The place of the stash `oid` in the list now.
fn place(reader: &Reader, repo: &Repo, oid: &Oid, stop: Stop) -> Result<Option<String>, Trouble> {
    let list = reader.stashes(repo, stop)?;
    let found = list.items.into_iter().find(|s| s.oid == *oid);
    // (never anything else than the form that hdir knows)
    Ok(found.map(|s| s.place).filter(|place| {
        let number = place
            .strip_prefix("stash@{")
            .and_then(|p| p.strip_suffix('}'));
        number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    }))
}

/// Is a submodule checked out? To put the changes away git asks each of them
/// for its own, and that runs what its settings and hooks say (measured,
/// also with `-q`): nobody was asked about those.
fn has_submodule(reader: &Reader, repo: &Repo, stop: Stop) -> Result<bool, Trouble> {
    let done = reader.ok(&git::tracked_args(&repo.top, &[]), WIDE, stop)?;
    let submodules = git::parse_tracked(&done.out).1;
    let there = |path: &OsString| match git::on_disk(&repo.top, path) {
        Some(at) => at.join(".git").symlink_metadata().is_ok(),
        None => true,
    };
    Ok(done.truncated || submodules.iter().any(there))
}

impl Writer {
    pub(crate) fn try_stash(
        &self,
        reader: &Reader,
        repo: &Repo,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        let Some(act) = &order.stash else {
            return Ok(refused("?"));
        };
        if let Act::Take(stash) | Act::Drop(stash) = act
            && place(reader, repo, &stash.oid, stop)?.is_none()
        {
            return Ok(End::Moved(vec![stash.message.clone()]));
        }
        // the commit whose files come into the work tree
        let brings = match act {
            Act::Drop(_) => None,
            Act::Take(stash) => Some(stash.oid.clone()),
            Act::Push { .. } => {
                let Some(head) = at(reader, repo, b"HEAD", stop)? else {
                    return Ok(refused(t(
                        "첫 커밋 전에는 stash를 만들 수 없음",
                        "No stash before the first commit",
                    )));
                };
                if has_submodule(reader, repo, stop)? {
                    return Ok(refused(t(
                        "하위 저장소가 있으면 여기서 stash에 넣지 않습니다: 그 안의 설정이 프로그램을 실행할 수 있습니다. 터미널에서 git stash 하세요",
                        "No stash from here with a submodule: its own settings can run programs. Use git stash in a terminal",
                    )));
                }
                Some(head)
            }
        };
        if brings.is_some() {
            // (git would forget the merge: measured)
            if let Some(doing) = repo.doing().filter(|d| *d != Doing::Bisect) {
                return Ok(End::Refused(in_the_middle(doing)));
            }
            let (status, away) = reader.status(repo, stop)?;
            if status.items.iter().any(|i| i.section == Section::Conflict) {
                return Ok(refused(t(
                    "충돌한 파일이 있어 stash를 쓸 수 없음. 먼저 푸세요",
                    "There are files with conflicts: resolve them first",
                )));
            }
            if away > order.downloads {
                return Ok(End::AskDownload(away));
            }
        }
        let (consent, commands) = judge(reader, repo, brings.as_ref(), stop)?;
        if let Some(consent) = consent
            && order.once.as_ref() != Some(&consent.seal)
            && (consent.with.is_some() || !allowed(&consent.seal))
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let lock = repo.own.join("index.lock");
        if let Some(end) = locked(&lock).filter(|_| brings.is_some()) {
            return Ok(end);
        }
        let run = |args: &[OsString]| self.run_with(args, &ENGLISH, progress);
        let never: Stop = &|| false;
        let drop = |oid: &Oid| -> Result<Option<End>, Trouble> {
            let Some(place) = place(reader, repo, oid, never)? else {
                return Ok(None);
            };
            let ran = run(&args(repo, &["drop", "-q", &place]))?;
            let gone = ran.code == Some(0) && !ran.stopped;
            Ok((!gone).then(|| not_done(&lock, ran, &commands)))
        };
        let done = |oid: &Oid, ill: Option<End>| Stashed {
            oid: oid.clone(),
            conflicts: 0,
            kept: false,
            ill,
        };
        let end = match act {
            Act::Drop(stash) => match drop(&stash.oid)? {
                Some(ill) => return Ok(ill),
                None => done(&stash.oid, None),
            },
            Act::Push { message, untracked } => {
                let before = at(reader, repo, b"refs/stash", stop)?;
                let mut words = vec!["push", "-q"];
                words.extend(untracked.then_some("-u"));
                if !message.is_empty() {
                    words.extend(["-m", message.as_str()]);
                }
                let ran = run(&args(repo, &words))?;
                let well = ran.code == Some(0) && !ran.stopped;
                let now = at(reader, repo, b"refs/stash", never)?;
                let ill = !well || ran.tells(commands.only_git);
                let ill = ill.then(|| not_done(&lock, ran, &commands));
                match (now.filter(|now| before.as_ref() != Some(now)), ill) {
                    (Some(new), ill) => done(&new, ill),
                    (None, Some(ill)) => return Ok(ill),
                    // (git ends well then)
                    (None, None) => {
                        return Ok(refused(t(
                            "stash에 넣을 변경이 없음",
                            "No changes to stash",
                        )));
                    }
                }
            }
            Act::Take(stash) => {
                let ran = run(&args(repo, &["apply", "-q", stash.oid.as_str()]))?;
                let well = ran.code == Some(0) && !ran.stopped;
                if well && !ran.tells(commands.only_git) {
                    // (asked to stop only now: it stays, which is told)
                    let ill = match stop() {
                        true => Some(End::Stopped { lock: None }),
                        false => drop(&stash.oid)?,
                    };
                    let kept = ill.is_some();
                    let done = done(&stash.oid, ill);
                    return Ok(End::Stashed(Box::new(Stashed { kept, ..done })));
                }
                let status = reader.status(repo, never).map(|(status, _)| status);
                let conflicts = status.map_or(0, |status| {
                    let all = status.items.iter();
                    all.filter(|i| i.section == Section::Conflict).count()
                });
                let mut ill = not_done(&lock, ran, &commands);
                if !well && conflicts == 0 {
                    if let End::Failed { said, .. } = &mut ill {
                        said.push(
                            t(
                                "stash는 목록에 그대로 있습니다. 파일은 일부 바뀌었을 수 있으니 변경 목록(g)을 보세요.",
                                "The stash is still in the list. Some files may have changed: look at the changes (g).",
                            )
                            .into(),
                        );
                    }
                    return Ok(ill);
                }
                Stashed {
                    conflicts,
                    kept: true,
                    // (a conflict is no failure to show)
                    ..done(&stash.oid, (conflicts == 0).then_some(ill))
                }
            }
        };
        Ok(End::Stashed(Box::new(end)))
    }
}

fn in_the_middle(doing: Doing) -> String {
    let what = crate::git_commit::doing_name(doing);
    crate::tr!(
        "{what} 중에는 stash를 쓰지 않습니다. 터미널에서 끝낸 뒤 하세요",
        "No stash in the middle of {what}. End that in a terminal first"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::git_trust::Seal;
    use crate::gitstat::testgit::{alone, git};
    use std::path::Path;
    use std::time::Duration;

    const NEVER: Stop = &|| false;

    fn ask(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.envs(alone()).arg("-C").arg(dir);
        let out = cmd.args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn carry_with(dir: &Path, order: &Order, yes: &dyn Fn(&Seal) -> bool) -> End {
        let r = reader();
        Writer::alone(Duration::from_secs(20)).carry_out(
            &r,
            &|stop| r.open(dir, &|_| true, stop),
            order,
            yes,
            &Progress::default(),
        )
    }

    fn carry(dir: &Path, act: Act, yes: bool) -> End {
        carry_with(dir, &Order::stash(act), &|_| yes)
    }

    fn push(message: &str, untracked: bool) -> Act {
        Act::Push {
            message: message.into(),
            untracked,
        }
    }

    fn list(dir: &Path) -> Vec<Stash> {
        let r = reader();
        let repo = r.open(dir, &|_| true, NEVER).unwrap();
        r.stashes(&repo, NEVER).unwrap().items
    }

    fn well(end: End) -> Stashed {
        match end {
            End::Stashed(done) if done.ill.is_none() => *done,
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

    /// `a` and `b` are `1` in the only commit.
    fn one() -> Option<tempfile::TempDir> {
        let tmp = repo()?;
        write(tmp.path(), "a", "1\n");
        write(tmp.path(), "b", "1\n");
        commit_all(tmp.path(), "one");
        Some(tmp)
    }

    #[test]
    fn changes_go_away_and_come_back() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "22\n");
        write(d, "new", "n\n");
        let done = well(carry(d, push("--index 한글", false), false));
        let all = list(d);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].oid, done.oid);
        assert!(all[0].message.contains("--index 한글"), "{all:?}");
        assert_eq!((read(d, "a"), read(d, "new")), ("1".into(), "n".into()));
        // the others too, without a message
        write(d, "a", "333\n");
        well(carry(d, push("", true), false));
        assert!(!d.join("new").exists());
        let all = list(d);
        let took = well(carry(d, Act::Take(all[0].clone()), false));
        assert!(!took.kept && took.conflicts == 0);
        assert_eq!((read(d, "a"), read(d, "new")), ("333".into(), "n".into()));
        // that one is gone, not the other
        assert_eq!(list(d).len(), 1);
        assert_eq!(list(d)[0].oid, done.oid);
    }

    #[test]
    fn nothing_to_stash_is_told() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "new", "n\n");
        assert!(why(carry(d, push("x", false), false)).contains("변경이 없음"));
        assert!(list(d).is_empty());
        let Some(tmp) = repo() else { return };
        assert!(why(carry(tmp.path(), push("x", false), false)).contains("첫 커밋"));
    }

    /// The places move: the one that was shown is meant.
    #[test]
    fn a_stash_is_known_by_its_commit() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        for text in ["22\n", "333\n"] {
            write(d, "a", text);
            git(d, &["stash", "push", "-q", "-m", text.trim()]);
        }
        let seen = list(d).remove(0);
        assert!(seen.message.contains("333"));
        write(d, "a", "4444\n");
        git(d, &["stash", "push", "-q", "-m", "4444"]);
        well(carry(d, Act::Drop(seen.clone()), false));
        let left: Vec<_> = list(d).into_iter().map(|s| s.message).collect();
        assert!(
            left[0].contains("4444") && left[1].contains("22"),
            "{left:?}"
        );
        // not there any more: nothing else goes in its place
        for act in [Act::Drop(seen.clone()), Act::Take(seen)] {
            assert!(matches!(carry(d, act, true), End::Moved(_)));
        }
        assert_eq!(list(d).len(), 2);
        assert_eq!(read(d, "a"), "1");
    }

    #[test]
    fn with_a_conflict_the_stash_stays() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "22\n");
        git(d, &["stash", "push", "-q"]);
        write(d, "a", "333\n");
        commit_all(d, "two");
        let stash = list(d).remove(0);
        let done = well(carry(d, Act::Take(stash.clone()), false));
        assert_eq!((done.conflicts, done.kept), (1, true));
        assert_eq!(list(d).len(), 1);
        // and with conflicts there is none
        assert!(why(carry(d, Act::Take(stash), true)).contains("충돌"));
        assert!(why(carry(d, push("x", false), true)).contains("충돌"));
    }

    #[test]
    fn a_stash_that_git_does_not_take_out_stays() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "22\n");
        git(d, &["stash", "push", "-q"]);
        write(d, "a", "mine\n");
        match carry(d, Act::Take(list(d).remove(0)), false) {
            End::Failed { said, .. } => {
                assert!(said.iter().any(|l| l.trim() == "a"), "{said:?}");
                assert!(said.last().unwrap().contains("그대로"), "{said:?}");
            }
            end => panic!("{end:?}"),
        }
        assert_eq!((read(d, "a"), list(d).len()), ("mine".into(), 1));
    }

    /// git takes the changes, and forgets that there was a merge.
    #[test]
    fn nothing_in_the_middle_of_a_merge() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "22\n");
        write(d, ".git/MERGE_HEAD", &ask(d, &["rev-parse", "HEAD"]));
        assert!(why(carry(d, push("x", false), true)).contains("병합"));
        assert!(d.join(".git/MERGE_HEAD").exists());
        assert_eq!(read(d, "a"), "22");
    }

    #[test]
    fn hooks_of_the_work_tree_are_asked_about_each_time() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        git(d, &["config", "core.hooksPath", "hk"]);
        write(d, "a", "22\n");
        let mut order = Order::stash(push("x", false));
        let seal = match carry_with(d, &order, &|_| true) {
            End::AskRun(c) if c.with.is_some() => c.seal,
            end => panic!("{end:?}"),
        };
        assert!(list(d).is_empty());
        order.once = Some(seal);
        well(carry_with(d, &order, &|_| false));
        let stash = list(d).remove(0);
        assert!(matches!(
            carry(d, Act::Take(stash.clone()), true),
            End::AskRun(_)
        ));
        // dropping one writes no file of the work tree
        well(carry(d, Act::Drop(stash), false));
    }

    /// The bait first: git runs it, also with `-q`.
    #[test]
    fn a_submodule_keeps_changes_from_being_stashed() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        let sub = d.join("sub");
        std::fs::create_dir(&sub).unwrap();
        git(&sub, &["init", "-q", "-b", "main"]);
        write(&sub, "s", "1\n");
        commit_all(&sub, "one");
        commit_all(d, "with sub");
        write(d, "a", "22\n");
        assert!(why(carry(d, push("x", false), true)).contains("하위 저장소"));
        assert_eq!(read(d, "a"), "22");
        // one that is not checked out has nothing to run
        std::fs::rename(sub.join(".git"), d.join(".git/away")).unwrap();
        well(carry(d, push("x", false), false));
    }
}
