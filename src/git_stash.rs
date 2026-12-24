//! The stashes for the Git pane (HDIR-329, `docs/git.md` §5): put the
//! changes away, take them out again, drop one. The list belongs to all work
//! trees, and the places in it move: a stash is told by its commit.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::Path;

use crate::git::{self, Oid, Section, Stash};
use crate::git_do::{Allowed, End, Order, Progress, Verb, Writer, locked, not_done};
use crate::git_run::{Doing, Reader, Repo, Stop, Trouble, WIDE};
use crate::git_switch::{ENGLISH, at, judge};
use crate::i18n::t;
use crate::platform::os_from_bytes;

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
    /// That is so because it has a version that was staged only.
    pub staged: bool,
    /// So many repositories inside this one were left out.
    pub nested: usize,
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

fn nothing() -> End {
    refused(t("stash에 넣을 변경이 없음", "No changes to stash"))
}

fn args(repo: &Repo, words: &[&str]) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
    // no submodule is touched, and no file put elsewhere than it says
    for config in ["submodule.recurse=false", "merge.directoryRenames=false"] {
        args.extend(["-c".into(), config.into()]);
    }
    args.push("stash".into());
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

/// What stands at `path` (as git names it): `Some(true)` a folder,
/// `Some(false)` anything else, also what cannot be looked at.
fn stands(top: &Path, path: &[u8]) -> Option<bool> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let Some(at) = git::on_disk(top, &os_from_bytes(path.to_vec())) else {
        return Some(false);
    };
    match at.symlink_metadata() {
        Ok(meta) => Some(meta.is_dir()),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => None,
        Err(_) => Some(false),
    }
}

/// git says so when a folder took the place of a file, or a file that of a
/// folder: all is there in the end, and it ends with 0 (measured).
const BOTH: &str = "appears as both a file and as a directory";

/// So many files are looked at in a folder that stands in the way.
const MOST: usize = 10_000;

/// Is there nothing but tracked files in the folder `path`?
fn only_tracked(top: &Path, path: &[u8], tracked: &HashSet<Vec<u8>>) -> bool {
    let (mut folders, mut left) = (vec![path.to_vec()], MOST);
    while let Some(folder) = folders.pop() {
        let at = git::on_disk(top, &os_from_bytes(folder.clone()));
        let Some(Ok(list)) = at.map(std::fs::read_dir) else {
            return false;
        };
        for entry in list {
            let Ok(entry) = entry else { return false };
            let Some(now) = left.checked_sub(1) else {
                return false;
            };
            left = now;
            let mut name = folder.clone();
            name.push(b'/');
            name.extend_from_slice(&crate::platform::os_bytes(&entry.file_name()));
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => folders.push(name),
                Ok(_) if tracked.contains(&name) => {}
                _ => return false,
            }
        }
    }
    true
}

/// The file on the way to `path`, where there should be a folder.
pub(crate) fn on_the_way(top: &Path, path: &[u8], fine: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let slashes = path.iter().enumerate().filter(|(_, b)| **b == b'/');
    let mut folders = slashes.map(|(i, _)| &path[..i]);
    let file = folders.find(|p| stands(top, p) == Some(false) && !fine(p));
    file.map(<[u8]>::to_vec)
}

/// The names in an answer with a NUL behind each.
fn names(out: &[u8]) -> impl Iterator<Item = &[u8]> {
    out.split(|b| *b == 0).filter(|name| !name.is_empty())
}

struct Files {
    tracked: HashSet<Vec<u8>>,
}

impl Files {
    fn read(reader: &Reader, repo: &Repo, stop: Stop) -> Result<Files, Trouble> {
        let out = whole(reader, &git::tracked_args(&repo.top, &[]), stop)?;
        let paths = git::parse_tracked(&out).0;
        let tracked = names(&paths).map(<[u8]>::to_vec);
        Ok(Files {
            tracked: tracked.collect(),
        })
    }

    /// Would git remove something that is in no stash, or in no commit, to
    /// have a file (or nothing) at `path`? What it is.
    fn lost_at(&self, top: &Path, path: &[u8]) -> Option<Vec<u8>> {
        let tracked = |path: &[u8]| self.tracked.contains(path);
        let folder = || !only_tracked(top, path, &self.tracked);
        let here = stands(top, path) == Some(true) && folder();
        let way = || on_the_way(top, path, tracked);
        here.then(|| path.to_vec()).or_else(way)
    }
}

/// All that git answers to `args`.
fn whole(reader: &Reader, args: &[OsString], stop: Stop) -> Result<Vec<u8>, Trouble> {
    let done = reader.ok(args, WIDE, stop)?;
    match done.truncated {
        true => Err(Trouble::Failed(
            t(
                "파일이 너무 많아 확인하지 못함. 터미널에서 git stash 하세요",
                "too many files to look at: use git stash in a terminal",
            )
            .into(),
        )),
        false => Ok(done.out),
    }
}

fn changes(
    reader: &Reader,
    repo: &Repo,
    ask: &[&str],
    stop: Stop,
) -> Result<Vec<git::Raw>, Trouble> {
    let out = whole(reader, &reader.raw_args(repo, ask), stop)?;
    git::parse_raw(&out).ok_or_else(|| Trouble::Failed(format!("git {}", ask[0])))
}

fn shown(path: &[u8]) -> String {
    crate::compare_view::sanitize(&String::from_utf8_lossy(path))
}

/// `git stash push` puts the files back as they are in the commit: what
/// stands in their place goes, without a word (measured). Why it is not done.
fn push_loses(reader: &Reader, repo: &Repo, stop: Stop) -> Result<Option<End>, Trouble> {
    let marked = whole(reader, &git::marked_args(&repo.top), stop)?;
    let assumed = names(&marked).find(|r| r[0].is_ascii_lowercase());
    if let Some(path) = assumed.and_then(|r| r.get(2..)) {
        return Ok(Some(refused(&crate::tr!(
            "stash에 넣지 않음: git에 '바뀌지 않은 것으로 보기'(assume-unchanged)로 표시한 파일의 변경은 stash에 들어가지 않고, 다른 변경과 함께 넣으면 git이 되돌려 버립니다: {}",
            "Not stashed: changes of a file marked assume-unchanged are not put away, and git would reset them together with other changes: {}",
            shown(path)
        ))));
    }
    let files = Files::read(reader, repo, stop)?;
    let mut all = changes(reader, repo, &["diff-index", "HEAD"], stop)?;
    all.extend(changes(reader, repo, &["diff-files"], stop)?);
    for change in all {
        let lost = if change.new.0 == b"160000" {
            Some(change.path.clone())
        } else if change.gone() {
            files.lost_at(&repo.top, &change.path)
        } else {
            None
        };
        if let Some(path) = lost {
            return Ok(Some(refused(&crate::tr!(
                "stash에 넣지 않음: 커밋에 있는 파일의 자리에 다른 것이 있어 잃게 됩니다. 옮기거나 stage(t)하거나 커밋하세요: {}",
                "Not stashed: something else stands where the commit has a file, and would be lost. Move, stage (t) or commit it: {}",
                shown(&path)
            ))));
        }
    }
    Ok(None)
}

/// `git stash apply` writes over files that git ignores, without a word, and
/// stops half way at others that are not tracked (measured). Why it is not
/// done.
fn take_loses(
    reader: &Reader,
    repo: &Repo,
    stash: &Stash,
    stop: Stop,
) -> Result<Option<End>, Trouble> {
    let files = Files::read(reader, repo, stop)?;
    let ask = ["diff-tree", "-r", stash.base.as_str(), stash.oid.as_str()];
    let brings = changes(reader, repo, &ask, stop)?;
    let brings = brings.iter().filter(|change| !change.gone());
    let mut lost = brings.filter_map(|change| {
        let tracked = files.tracked.contains(&change.path);
        if change.new.0 == b"160000" && tracked {
            return None;
        }
        let file = stands(&repo.top, &change.path) == Some(false) && !tracked;
        let other = || files.lost_at(&repo.top, &change.path);
        file.then(|| change.path.clone()).or_else(other)
    });
    let mut lost = lost.next();
    if let Some(untracked) = stash.untracked.as_ref().filter(|_| lost.is_none()) {
        let out = whole(reader, &git::names_args(&repo.top, untracked), stop)?;
        lost = names(&out).find_map(|path| {
            let here = stands(&repo.top, path).map(|_| path.to_vec());
            here.or_else(|| on_the_way(&repo.top, path, |_| false))
        });
    }
    Ok(lost.map(|path| {
        // (on a disk that takes both for one, git writes over the other)
        let name = String::from_utf8_lossy(&path).to_lowercase();
        let same = |other: &&Vec<u8>| String::from_utf8_lossy(other).to_lowercase() == name;
        let other = files.tracked.iter().find(same);
        if let Some(other) = other.filter(|other| **other != path) {
            return refused(&crate::tr!(
                "꺼내지 않음: {}과(와) 대소문자만 다른 {}이(가) 있습니다. 터미널에서 git stash apply 하세요",
                "Not taken out: beside {} there is {}, which differs in case only. Use git stash apply in a terminal",
                shown(&path),
                shown(other)
            ));
        }
        refused(&crate::tr!(
            "꺼내지 않음: stash에 있는 파일의 자리에 git이 관리하지 않는 것이 있습니다. 먼저 옮기세요: {}",
            "Not taken out: something that git does not track stands where the stash has a file. Move it first: {}",
            shown(&path)
        ))
    }))
}

/// Is a file staged in the stash, also as deleted, in another way than its
/// changes have it? `apply` leaves that out.
fn has_staged_only(
    reader: &Reader,
    repo: &Repo,
    stash: &Stash,
    stop: Stop,
) -> Result<bool, Trouble> {
    let base = stash.base.as_str();
    let index = format!("{}^2", stash.oid.as_str());
    let staged = changes(reader, repo, &["diff-tree", "-r", base, &index], stop)?;
    let files = changes(
        reader,
        repo,
        &["diff-tree", "-r", base, stash.oid.as_str()],
        stop,
    )?;
    let files: HashMap<_, _> = files.into_iter().map(|c| (c.path, c.new)).collect();
    let only = |c: &git::Raw| files.get(&c.path) != Some(&c.new);
    Ok(staged.iter().any(only))
}

/// The commit that git says it dropped.
fn dropped(text: &str) -> Option<Oid> {
    let line = text.lines().rfind(|l| l.starts_with("Dropped "))?;
    let hash = line.rsplit_once('(')?.1.strip_suffix(')')?;
    Oid::parse(hash.as_bytes())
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
        let mut nested = 0;
        if brings.is_some() {
            // (git would forget the merge: measured)
            if let Some(doing) = repo.doing().filter(|d| *d != Doing::Bisect) {
                return Ok(End::Refused(in_the_middle(doing)));
            }
            let (status, mut away) = reader.status(repo, stop)?;
            if status.items.iter().any(|i| i.section == Section::Conflict) {
                return Ok(refused(t(
                    "충돌한 파일이 있어 stash를 쓸 수 없음. 먼저 푸세요",
                    "There are files with conflicts: resolve them first",
                )));
            }
            if let Act::Push {
                untracked: true, ..
            } = act
            {
                let all = whole(reader, &reader.untracked_args(repo, OsStr::new("")), stop)?;
                let (inner, files): (Vec<_>, Vec<_>) =
                    names(&all).partition(|path| path.ends_with(b"/"));
                nested = inner.len();
                // (git would make a stash with nothing in it)
                let tracked = |i: &git::Item| i.section != Section::Untracked;
                if files.is_empty() && !status.cut && !status.items.iter().any(tracked) {
                    return Ok(nothing());
                }
                let files: Vec<_> = files.iter().map(|p| os_from_bytes(p.to_vec())).collect();
                away += reader.away(repo, &files, stop)?;
            }
            if away > order.downloads {
                return Ok(End::AskDownload(away));
            }
        }
        // (its files that were not tracked are in a commit of their own)
        let more = match act {
            Act::Take(stash) => stash.untracked.as_ref(),
            _ => None,
        };
        let (consent, commands) = judge(reader, repo, brings.as_ref(), more, stop)?;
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
        let staged = match act {
            Act::Take(stash) => {
                if let Some(end) = take_loses(reader, repo, stash, stop)? {
                    return Ok(end);
                }
                has_staged_only(reader, repo, stash, stop)?
            }
            Act::Push { .. } => {
                if let Some(end) = push_loses(reader, repo, stop)? {
                    return Ok(end);
                }
                false
            }
            Act::Drop(_) => false,
        };
        let run = |args: &[OsString]| self.run_with(args, &ENGLISH, progress);
        let never: Stop = &|| false;
        let try_drop = |oid: &Oid| -> Result<Option<End>, Trouble> {
            let Some(place) = place(reader, repo, oid, never)? else {
                return Ok(None);
            };
            // (without `-q` it says which one)
            let ran = run(&args(repo, &["drop", &place]))?;
            if ran.code != Some(0) || ran.stopped {
                return Ok(Some(not_done(&lock, ran, &commands)));
            }
            let other = dropped(&ran.text()).filter(|gone| gone != oid);
            Ok(other.map(|gone| {
                let why = crate::tr!(
                    "다른 stash가 버려짐 · 되살리기: git stash store {}",
                    "another stash was dropped · to get it back: git stash store {}",
                    gone.short()
                );
                let how = t(
                    "그사이 다른 프로그램이 stash 목록을 바꿨습니다. 버리려던 stash는 목록에 있습니다.",
                    "Another program changed the list meanwhile. The stash that was to go is still in it.",
                );
                End::Failed {
                    said: vec![why.clone(), how.into()],
                    record: why.clone(),
                    why,
                }
            }))
        };
        // (after something was changed no error may look as if nothing was)
        let drop = |oid: &Oid| try_drop(oid).unwrap_or_else(|why| Some(End::Trouble(why)));
        let done = |oid: &Oid, ill: Option<End>| Stashed {
            oid: oid.clone(),
            conflicts: 0,
            kept: false,
            staged: false,
            nested: 0,
            ill,
        };
        let end = match act {
            Act::Drop(stash) => match drop(&stash.oid) {
                Some(ill) => return Ok(ill),
                None => done(&stash.oid, None),
            },
            Act::Push { message, untracked } => {
                // (all work trees have one list, and others may write it too)
                let before = reader.stashes(repo, stop)?.items;
                let mut words = vec!["push", "-q"];
                words.extend(untracked.then_some("-u"));
                if !message.is_empty() {
                    words.extend(["-m", message.as_str()]);
                }
                let mut ran = run(&args(repo, &words))?;
                ran.forget(BOTH);
                // (they are counted)
                ran.forget("Ignoring path ");
                let well = ran.code == Some(0) && !ran.stopped;
                let new = match reader.stashes(repo, never) {
                    Ok(list) => list.items.into_iter().find(|new| {
                        Some(&new.base) == brings.as_ref()
                            && before.iter().all(|old| old.oid != new.oid)
                    }),
                    Err(why) => {
                        let look = t(
                            "변경이 stash에 들어갔을 수 있습니다. 목록(s)을 다시 읽어(r) 보세요.",
                            "The changes may be in the stash: read the list (s) again (r).",
                        );
                        return Ok(End::Failed {
                            why: t(
                                "stash 목록을 읽지 못해 결과를 모름",
                                "the list could not be read, so it is not known what came of it",
                            )
                            .into(),
                            said: vec![look.into(), why.text()],
                            record: why.text(),
                        });
                    }
                };
                let ill = !well || ran.tells(commands.only_git);
                let ill = ill.then(|| not_done(&lock, ran, &commands));
                match (new, ill) {
                    (Some(new), ill) => Stashed {
                        nested,
                        ..done(&new.oid, ill)
                    },
                    (None, Some(ill)) => return Ok(ill),
                    // (git ends well then)
                    (None, None) => return Ok(nothing()),
                }
            }
            Act::Take(stash) => {
                let mut ran = run(&args(repo, &["apply", "-q", stash.oid.as_str()]))?;
                ran.forget(BOTH);
                let well = ran.code == Some(0) && !ran.stopped;
                // (what it writes when all is well is not the same in each
                // git: "Auto-merging", "Already up to date.")
                if well && !ran.tells(false) {
                    if staged {
                        let done = done(&stash.oid, None);
                        return Ok(End::Stashed(Box::new(Stashed {
                            kept: true,
                            staged,
                            ..done
                        })));
                    }
                    // (asked to stop only now: it stays, which is told)
                    let ill = match stop() {
                        true => Some(End::Stopped { lock: None }),
                        false => drop(&stash.oid),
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
                // (a conflict is no failure to show; these are)
                let more = ran.stopped
                    || lock.symlink_metadata().is_ok()
                    || ran.text().contains("could not restore untracked files");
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
                    ..done(&stash.oid, (conflicts == 0 || more).then_some(ill))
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

    /// An older git (seen: 2.33) does not stash a folder in the place of a
    /// file, nor beside a repository: it fails, and all stays as it was.
    fn pushed(dir: &Path, act: Act) -> Option<Stashed> {
        let state = || {
            (
                ask(dir, &["status", "--porcelain", "-uall"]),
                list(dir).len(),
            )
        };
        let before = state();
        match carry(dir, act, false) {
            End::Failed { .. } if old_git() => {
                assert_eq!(state(), before);
                None
            }
            end => Some(well(end)),
        }
    }

    fn old_git() -> bool {
        let said = ask(Path::new("."), &["--version"]);
        let mut numbers = said
            .trim_start_matches("git version ")
            .split('.')
            .map(|n| n.parse::<u32>().unwrap());
        (numbers.next().unwrap(), numbers.next().unwrap()) < (2, 40)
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
        // a hook that was not tracked is named too
        write(d, "hk/post-checkout", "x");
        write(d, "a", "22\n");
        git(d, &["stash", "push", "-q", "-u", "-m", "y"]);
        match carry(d, Act::Take(list(d).remove(0)), true) {
            End::AskRun(c) => assert_eq!(c.with.unwrap().hooks.unwrap(), ["post-checkout"]),
            end => panic!("{end:?}"),
        }
        // dropping one writes no file of the work tree
        well(carry(d, Act::Drop(stash), false));
    }

    /// (What git would run there was measured by hand.)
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

    /// Each of these is gone after `git stash push`, and in no stash.
    #[test]
    fn what_a_push_would_lose_keeps_it_from_being_done() {
        type Case = (&'static str, fn(&Path));
        let lose: [Case; 5] = [
            ("a folder for a file", |d| {
                std::fs::remove_file(d.join("a")).unwrap();
                write(d, "a/x", "mine");
            }),
            ("a file for a folder", |d| {
                std::fs::remove_dir_all(d.join("d")).unwrap();
                write(d, "d", "mine");
            }),
            ("an ignored one", |d| {
                write(d, ".git/info/exclude", "x\n");
                std::fs::remove_file(d.join("a")).unwrap();
                write(d, "a/x", "mine");
            }),
            ("a repository for a file", |d| {
                std::fs::remove_file(d.join("a")).unwrap();
                write(d, "a/x", "mine");
                git(&d.join("a"), &["init", "-q", "-b", "main"]);
                commit_all(&d.join("a"), "inner");
            }),
            ("assume unchanged", |d| {
                git(d, &["update-index", "--assume-unchanged", "a"]);
                write(d, "a", "mine");
            }),
        ];
        for (name, make) in lose {
            for untracked in [false, true] {
                let Some(tmp) = one() else { return };
                let d = tmp.path();
                write(d, "d/x", "1\n");
                commit_all(d, "two");
                make(d);
                write(d, "b", "changed\n");
                let end = carry(d, push("x", untracked), true);
                assert!(why(end).contains("넣지 않음"), "{name}");
                assert!(list(d).is_empty(), "{name}");
                assert_eq!(read(d, "b"), "changed", "{name}");
                let mine = ["a", "a/x", "d"].iter().map(|f| d.join(f));
                let mine = mine.filter_map(|f| std::fs::read_to_string(f).ok());
                assert!(mine.into_iter().any(|text| text == "mine"), "{name}");
            }
        }
    }

    /// `a` becomes `a/x`: with all of it staged nothing is lost.
    #[test]
    fn a_file_that_became_a_folder_comes_back_when_it_was_staged() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        std::fs::remove_file(d.join("a")).unwrap();
        write(d, "a/x", "mine\n");
        git(d, &["add", "-A"]);
        if pushed(d, push("x", false)).is_none() {
            assert_eq!(read(d, "a/x"), "mine");
            return;
        }
        assert!(d.join("a").is_file());
        let done = well(carry(d, Act::Take(list(d).remove(0)), false));
        assert!(!done.kept && list(d).is_empty());
        assert_eq!(read(d, "a/x"), "mine");
        // and a folder that became a file
        commit_all(d, "a folder");
        std::fs::remove_dir_all(d.join("a")).unwrap();
        write(d, "a", "a file\n");
        git(d, &["add", "-A"]);
        well(carry(d, push("y", false), false));
        assert_eq!(read(d, "a/x"), "mine");
        let done = well(carry(d, Act::Take(list(d).remove(0)), false));
        assert!(!done.kept && list(d).is_empty());
        assert_eq!(read(d, "a"), "a file");
    }

    /// git writes over a file that it ignores without a word.
    #[test]
    fn a_file_in_the_place_of_a_stashed_one_keeps_it_from_being_taken_out() {
        for (new, ignored) in [("x.log", true), ("x.log", false), ("x.log/in", true)] {
            for untracked in [false, true] {
                let Some(tmp) = one() else { return };
                let d = tmp.path();
                write(d, "x.log", "stashed\n");
                write(d, "a", "22\n");
                if !untracked {
                    git(d, &["add", "x.log"]);
                }
                well(carry(d, push("x", untracked), false));
                assert!(!d.join("x.log").exists());
                if ignored {
                    write(d, ".git/info/exclude", "x.log\n");
                }
                write(d, new, "mine\n");
                let end = carry(d, Act::Take(list(d).remove(0)), true);
                assert!(why(end).contains("x.log"), "{new} {ignored} {untracked}");
                assert_eq!(read(d, new), "mine");
                assert_eq!(read(d, "a"), "1", "nothing was changed");
                assert_eq!(list(d).len(), 1);
            }
        }
    }

    /// git says "Already up to date." or "Auto-merging" then.
    #[test]
    fn a_stash_that_git_talks_about_is_dropped_all_the_same() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "new", "1\n");
        well(carry(d, push("x", true), false));
        let done = well(carry(d, Act::Take(list(d).remove(0)), false));
        assert!(!done.kept && done.ill.is_none(), "{done:?}");
        assert!(list(d).is_empty() && read(d, "new") == "1");
        let lines = |first: &str, last: &str| format!("{first}\n{}{last}\n", "-\n".repeat(20));
        write(d, "a", &lines("1", "1"));
        commit_all(d, "long");
        write(d, "a", &lines("2", "1"));
        well(carry(d, push("y", false), false));
        write(d, "a", &lines("1", "2"));
        commit_all(d, "other end");
        let done = well(carry(d, Act::Take(list(d).remove(0)), false));
        assert!(!done.kept && done.ill.is_none(), "{done:?}");
        assert_eq!(read(d, "a"), lines("2", "2").trim_end());
    }

    #[test]
    fn a_version_that_was_staged_only_keeps_the_stash() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "a", "staged\n");
        git(d, &["add", "a"]);
        write(d, "a", "22\n");
        well(carry(d, push("x", false), false));
        let done = well(carry(d, Act::Take(list(d).remove(0)), false));
        assert!(done.kept && done.staged && done.ill.is_none(), "{done:?}");
        assert_eq!(read(d, "a"), "22");
        assert_eq!(list(d).len(), 1);
    }

    #[test]
    fn a_deletion_that_was_staged_only_keeps_the_stash() {
        type Case = (&'static str, bool, fn(&Path));
        let cases: [Case; 4] = [
            ("another text", true, |d| {
                git(d, &["rm", "-q", "--cached", "a"]);
                write(d, "a", "22\n");
            }),
            ("the same text", true, |d| {
                git(d, &["rm", "-q", "--cached", "a"])
            }),
            // the changes have these too
            ("gone", false, |d| git(d, &["rm", "-q", "a"])),
            ("moved", false, |d| git(d, &["mv", "a", "c"])),
        ];
        for (name, only, make) in cases {
            let Some(tmp) = one() else { return };
            let d = tmp.path();
            make(d);
            well(carry(d, push("x", false), false));
            let done = well(carry(d, Act::Take(list(d).remove(0)), false));
            assert_eq!((done.kept, done.staged), (only, only), "{name}: {done:?}");
            assert_eq!(list(d).len(), usize::from(only), "{name}");
        }
    }

    #[test]
    fn the_dropped_commit_is_read() {
        let id = "a".repeat(40);
        let said = format!("warning: x\nDropped stash@{{0}} ({id})\n");
        assert_eq!(dropped(&said).unwrap().as_str(), id);
        assert_eq!(dropped("Dropped"), None);
    }

    /// `apply -q` does not look into the submodules, with the gitlink changed
    /// or not, and with a conflict: a plain `status` is the bait.
    #[test]
    fn a_submodule_runs_nothing_of_its_own_when_a_stash_is_taken_out() {
        for case in ["clean", "conflict", "gitlink"] {
            let Some(tmp) = one() else { return };
            let d = tmp.path();
            let sub = d.join("sub");
            write(&sub, "s", "1\n");
            git(&sub, &["init", "-q", "-b", "main"]);
            commit_all(&sub, "one");
            commit_all(d, "with sub");
            write(d, "a", "22\n");
            if case == "gitlink" {
                write(&sub, "s", "2\n");
                commit_all(&sub, "two");
                git(d, &["add", "sub"]);
            }
            git(d, &["stash", "push", "-q", "-m", "x"]);
            if case == "conflict" {
                write(d, "a", "333\n");
                commit_all(d, "three");
            }
            let bait = d.join(".git/bait");
            let to = bait.to_string_lossy().replace('\\', "/");
            let program = format!("#!/bin/sh\necho x >> '{to}'\n");
            for name in [".git/f.sh", "sub/.git/hooks/post-index-change"] {
                write(d, name, &program);
                #[cfg(unix)]
                {
                    let run = std::os::unix::fs::PermissionsExt::from_mode(0o755);
                    std::fs::set_permissions(d.join(name), run).unwrap();
                }
            }
            let at = d.join(".git/f.sh").to_string_lossy().replace('\\', "/");
            git(&sub, &["config", "core.fsmonitor", &at]);
            write(&sub, "s", "333\n");
            let _ = std::fs::remove_file(&bait);
            let end = carry(d, Act::Take(list(d).remove(0)), false);
            assert!(!bait.exists(), "{case}: {end:?}");
            let done = well(end);
            assert_eq!(done.conflicts, usize::from(case == "conflict"), "{case}");
            git(d, &["status"]);
            assert!(bait.exists(), "{case}: the bait does not work");
        }
    }

    /// git leaves a repository inside this one where it is, and says so.
    #[test]
    fn a_repository_inside_is_left_out_and_counted() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        write(d, "in/z", "1\n");
        git(&d.join("in"), &["init", "-q", "-b", "main"]);
        commit_all(&d.join("in"), "inner");
        assert!(why(carry(d, push("x", true), false)).contains("변경이 없음"));
        assert!(list(d).is_empty());
        write(d, "new", "1\n");
        let Some(done) = pushed(d, push("x", true)) else {
            assert!(read(d, "in/z") == "1" && read(d, "new") == "1");
            return;
        };
        assert_eq!(done.nested, 1);
        assert!(read(d, "in/z") == "1" && !d.join("new").exists());
    }

    /// On a disk that takes both names for one, and on one that does not.
    #[test]
    fn a_name_that_differs_in_case_only_is_named() {
        let Some(tmp) = one() else { return };
        let d = tmp.path();
        git(d, &["mv", "b", "B"]);
        well(carry(d, push("x", false), false));
        write(d, "B", "1\n");
        let end = why(carry(d, Act::Take(list(d).remove(0)), false));
        assert!(end.contains("대소문자"), "{end}");
        assert_eq!(list(d).len(), 1);
    }
}
