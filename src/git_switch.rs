//! Another branch for the Git pane, or a new one (HDIR-329, `docs/git.md`
//! §5). Two things differ from the other writes: the submodules' own programs
//! are kept from running by how git is called, and hooks that lie in the work
//! tree are those of the other branch when git runs them.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::git::{self, Branch, Oid};
use crate::git_do::{Allowed, End, Order, Progress, Ran, Verb, Writer, locked, not_done};
use crate::git_run::{Doing, PLAIN, Reader, Repo, Stop, Trouble};
use crate::git_trust::Seal;
use crate::git_write::{self, Commands, Consent, Way, With, way};
use crate::i18n::t;
use crate::platform::os_from_bytes;

/// What the user asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum To {
    /// This one of the list, as it was there.
    Branch(Branch),
    /// A new one with this name, where HEAD is.
    New(String),
}

/// HEAD is on that branch now.
#[derive(Debug, PartialEq, Eq)]
pub struct Switched {
    pub name: String,
    /// The branch was made for it.
    pub made: bool,
    /// The commit that was left, when no branch has it, or (`false`) that
    /// could not be found out.
    pub left: Option<(Oid, bool)>,
    /// Folders of the panels that this branch does not have.
    pub gone: Vec<PathBuf>,
    /// Not all is well: a hook after it failed, git was stopped there, or it
    /// said something (a file that it could not write).
    pub ill: Option<End>,
}

/// What git is to do.
struct Plan {
    /// The whole name HEAD is to have then.
    head: Vec<u8>,
    /// The commit whose files come (a new branch here writes none).
    brings: Option<Oid>,
    args: Vec<OsString>,
}

/// The highest folder that is missing, or a file now, on the way to `dir`. Blocking.
pub fn missing(dir: &Path) -> Option<PathBuf> {
    let gone = |p: &&Path| crate::platform::no_folder(p);
    dir.ancestors()
        .take_while(gone)
        .last()
        .map(Path::to_path_buf)
}

/// Why hdir does not switch to `branch` at all.
pub fn refusal(branch: &Branch) -> Option<String> {
    let short = short(&branch.refname);
    if branch.current {
        return Some(t("이미 이 브랜치에 있음", "Already on this branch").into());
    }
    if branch.in_worktree {
        return Some(
            t(
                "다른 작업 폴더에서 쓰는 브랜치라 전환할 수 없음",
                "Another work tree uses this branch: no switch to it",
            )
            .into(),
        );
    }
    // git takes these for something else than a branch
    let odd = short.starts_with(b"-") || matches!(short, b"HEAD" | b"@");
    // (git for Windows makes a name of its own of other bytes)
    let unread = cfg!(windows) && std::str::from_utf8(short).is_err();
    (odd || unread).then(|| {
        t(
            "git이 다른 뜻으로 읽을 이름이라 여기서 전환하지 않음",
            "Not from here: git would take this name for something else",
        )
        .into()
    })
}

/// A branch as it is typed in a command.
fn short(refname: &[u8]) -> &[u8] {
    let bare = refname.strip_prefix(b"refs/heads/");
    bare.or_else(|| refname.strip_prefix(b"refs/remotes/"))
        .unwrap_or(refname)
}

fn refname(name: &[u8]) -> Vec<u8> {
    [b"refs/heads/", name].concat()
}

/// `name` in `refs/remotes/origin/name`, by the remotes of the settings: the
/// name of one may have a `/` in it, and the longest that fits is meant.
fn without_remote<'a>(refname: &'a [u8], remotes: &[Vec<u8>]) -> Option<&'a [u8]> {
    let rest = refname.strip_prefix(b"refs/remotes/")?;
    let names = remotes.iter().filter_map(|remote| {
        let name = rest.strip_prefix(&remote[..])?.strip_prefix(b"/")?;
        (!name.is_empty()).then_some(name)
    });
    names.min_by_key(|name| name.len())
}

fn refused(why: &str) -> End {
    End::Refused(why.into())
}

/// `Ok(None)`: there is no such branch.
pub(crate) fn at(
    reader: &Reader,
    repo: &Repo,
    name: &[u8],
    stop: Stop,
) -> Result<Option<Oid>, Trouble> {
    match reader.ok(&git::ref_args(&repo.top, name), PLAIN, stop) {
        Err(Trouble::Failed(_)) => Ok(None),
        done => Ok(Oid::parse(
            done?.out.split(|b| *b == b' ').next().unwrap_or_default(),
        )),
    }
}

/// The whole name of the branch HEAD is on; `None`: on none, or not known.
pub(crate) fn head(reader: &Reader, repo: &Repo) -> Option<Vec<u8>> {
    let done = reader.ok(&git::on_branch_args(&repo.top), PLAIN, &|| false);
    Some(done.ok()?.out.trim_ascii_end().to_vec())
}

/// `Err`: why not.
fn plan(reader: &Reader, repo: &Repo, to: &To, stop: Stop) -> Result<Result<Plan, End>, Trouble> {
    let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
    // With `-q` git does not look into the submodules for its report: their
    // own settings would run programs nobody was asked about (measured).
    // (an ignored file may be the only copy: git would write over it)
    let options = [
        "switch",
        "-q",
        "--no-guess",
        "--no-recurse-submodules",
        "--no-overwrite-ignore",
    ];
    args.extend(options.map(OsString::from));
    let taken = |name: &[u8]| {
        End::Refused(crate::tr!(
            "같은 이름의 브랜치가 이미 있음: {}",
            "There is a branch of that name: {}",
            String::from_utf8_lossy(name)
        ))
    };
    let branch = match to {
        To::New(name) => {
            // (`@{-1}` is the name of another one for git)
            let same = !name.starts_with('-')
                && match reader.ok(&git::check_name_args(&repo.top, name), PLAIN, stop) {
                    Err(Trouble::Failed(_)) => false,
                    done => done?.out.trim_ascii_end() == name.as_bytes(),
                };
            if !same || matches!(&name[..], "@" | "HEAD") {
                return Ok(Err(End::Refused(crate::tr!(
                    "브랜치 이름으로 쓸 수 없음: {name}",
                    "Not a name for a branch: {name}"
                ))));
            }
            let head = refname(name.as_bytes());
            if at(reader, repo, &head, stop)?.is_some() {
                return Ok(Err(taken(name.as_bytes())));
            }
            args.extend(["-c".into(), name.into()]);
            return Ok(Ok(Plan {
                head,
                brings: None,
                args,
            }));
        }
        To::Branch(branch) => branch,
    };
    if let Some(why) = refusal(branch) {
        return Ok(Err(End::Refused(why)));
    }
    if at(reader, repo, &branch.refname, stop)?.as_ref() != Some(&branch.oid) {
        return Ok(Err(End::Moved(vec![branch.name.clone()])));
    }
    let brings = Some(branch.oid.clone());
    if !branch.remote {
        let name = short(&branch.refname);
        args.push(os_from_bytes(name.to_vec()));
        return Ok(Ok(Plan {
            head: branch.refname.clone(),
            brings,
            args,
        }));
    }
    let remotes = git_write::remotes(reader, repo, stop)?;
    let Some(name) = without_remote(&branch.refname, &remotes) else {
        return Ok(Err(refused(t(
            "어느 원격의 브랜치인지 설정에 없음. 터미널에서 하세요",
            "The settings do not say which remote has this branch. Use a terminal",
        ))));
    };
    if name.starts_with(b"-") || matches!(name, b"HEAD" | b"@") {
        return Ok(Err(refused(t(
            "git이 다른 뜻으로 읽을 이름이라 여기서 전환하지 않음",
            "Not from here: git would take this name for something else",
        ))));
    }
    let head = refname(name);
    if at(reader, repo, &head, stop)?.is_some() {
        return Ok(Err(taken(name)));
    }
    args.extend(["-c".into(), os_from_bytes(name.to_vec()), "--track".into()]);
    // (whole: a tag may have the short name)
    args.push(os_from_bytes(branch.refname.clone()));
    Ok(Ok(Plan { head, brings, args }))
}

/// Can a switch change the hooks in the folder `at`? What git writes is not
/// worked out (replaced objects, a missing index and sparse rules all change
/// that), only whether it could write there.
fn hooks_change(at: &Path, top: &Path) -> bool {
    let there = |path: &Path| way(path, top) != Way::Elsewhere;
    if there(at) {
        return true;
    }
    match std::fs::read_dir(at) {
        // (not there: nothing puts one there)
        Err(_) => false,
        Ok(mut all) => all.any(|e| e.map_or(true, |e| there(&e.path()))),
    }
}

/// The files that `commit` has in the folder of the hooks `at`, to show.
/// `None`: not known, as the path may lead there in another way (a link, a
/// name spelled in another way).
fn hooks_of(
    reader: &Reader,
    repo: &Repo,
    commit: &Oid,
    at: &Path,
    stop: Stop,
) -> Result<Option<Vec<String>>, Trouble> {
    use std::path::Component::Normal;
    let Ok(rel) = at.strip_prefix(&repo.top) else {
        return Ok(None);
    };
    let (mut here, mut path) = (repo.top.clone(), OsString::new());
    let mut parts = Vec::new();
    for part in rel.components() {
        let (Normal(name), Some(text)) = (part, part.as_os_str().to_str()) else {
            return Ok(None);
        };
        here.push(name);
        // (a folder that is a link now may stay one)
        if here.symlink_metadata().is_ok_and(|meta| !meta.is_dir()) {
            return Ok(None);
        }
        parts.push(text);
    }
    // (no commit has a `.git`: a hook there leads to the files in another way,
    // and so does a link)
    let link = |entry: std::io::Result<std::fs::DirEntry>| {
        let kind = entry.and_then(|entry| entry.file_type());
        kind.map_or(true, |kind| kind.is_symlink())
    };
    let own = parts.first().is_none_or(|p| p.eq_ignore_ascii_case(".git"));
    if own || std::fs::read_dir(at).is_ok_and(|mut list| list.any(link)) {
        return Ok(None);
    }
    for depth in 0..=parts.len() {
        let list = match reader.ok(&git::folder_args(&repo.top, commit, &path), PLAIN, stop) {
            Err(Trouble::Stopped) => return Err(Trouble::Stopped),
            Ok(done) if !done.truncated => git::parse_folder(&done.out),
            _ => return Ok(None),
        };
        let Some(part) = parts.get(depth) else {
            let files = list.into_iter().filter(|(kind, _)| kind == "blob");
            let hooks = files.map(|(_, name)| name);
            return Ok(Some(hooks.filter(|n| !n.ends_with(".sample")).collect()));
        };
        match list.iter().find(|(_, name)| name == part) {
            Some((kind, _)) if kind == "tree" => {}
            Some(_) => return Ok(None),
            None => {
                let plain = part.is_ascii() && !part.contains('~') && !part.ends_with(['.', ' ']);
                let other = list
                    .iter()
                    .any(|(_, name)| name.eq_ignore_ascii_case(part) || !name.is_ascii());
                return Ok((plain && !other).then(Vec::new));
            }
        }
        if !path.is_empty() {
            path.push("/");
        }
        path.push(part);
    }
    Ok(None)
}

/// What to ask about, as [`git_write::judge`] says it. Hooks that may come
/// with the files of `new` cannot be shown before, and are not known the next
/// time either: the yes is for this once ([`Order::once`]). `more`: a commit
/// whose files come beside those.
pub(crate) fn judge(
    reader: &Reader,
    repo: &Repo,
    new: Option<&Oid>,
    more: Option<&Oid>,
    stop: Stop,
) -> Result<(Option<Consent>, Commands), Trouble> {
    let (consent, mut commands) = git_write::judge(reader, repo, stop)?;
    let at = commands.hooks_at.clone();
    // (a folder that the repository names is asked about wherever it seems
    // to be: a path can be spelled in more ways than are known here)
    let change = |_: &&Oid| commands.hooks_named || hooks_change(&at, &repo.top);
    let Some(new) = new.filter(change) else {
        return Ok((consent, commands));
    };
    commands.only_git = false;
    let mut hooks = hooks_of(reader, repo, new, &at, stop)?;
    if let Some(more) = more {
        // (one that is not known: neither is the whole)
        let more = hooks_of(reader, repo, more, &at, stop)?;
        hooks = hooks.zip(more).map(|(mut all, more)| {
            all.extend(more);
            all.sort();
            all.dedup();
            all
        });
    }
    let mut consent = consent.unwrap_or_else(|| Consent {
        own: repo.own.clone(),
        seal: Seal::of_write(&repo.own, &[], &at, &[]),
        hooks_at: at,
        hooks: Vec::new(),
        settings: Vec::new(),
        with: None,
    });
    consent.seal = consent.seal.with(new.as_str());
    consent.with = Some(With {
        commit: new.short().into(),
        hooks,
    });
    Ok((Some(consent), commands))
}

/// The commit HEAD is at, when it is on no branch and none has that commit
/// (`false`: that is not known): after a switch only the reflog does.
fn alone(reader: &Reader, repo: &Repo, stop: Stop) -> Result<Option<(Oid, bool)>, Trouble> {
    if head(reader, repo).is_some() {
        return Ok(None);
    }
    let oid = match reader.ok(&git::head_args(&repo.top), PLAIN, stop) {
        Err(Trouble::Failed(_)) => None,
        done => Oid::parse(done?.out.split(|b| *b == b'\n').next().unwrap_or_default()),
    };
    let Some(oid) = oid else {
        return Ok(None);
    };
    match reader.ok(&git::holds_args(&repo.top, &oid), PLAIN, stop) {
        Err(Trouble::Stopped) => Err(Trouble::Stopped),
        Ok(done) if !done.out.is_empty() => Ok(None),
        done => Ok(Some((oid, done.is_ok()))),
    }
}

impl Order {
    pub fn switch(to: To) -> Order {
        Order {
            to: Some(to),
            ..Order::of(Verb::Switch)
        }
    }
}

impl Writer {
    pub(crate) fn try_switch(
        &self,
        reader: &Reader,
        repo: &Repo,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        let Some(to) = &order.to else {
            return Ok(refused("?"));
        };
        if let Some(doing) = repo.doing() {
            return Ok(End::Refused(in_the_middle(doing)));
        }
        let plan = match plan(reader, repo, to, stop)? {
            Ok(plan) => plan,
            Err(end) => return Ok(end),
        };
        if head(reader, repo).as_ref() == Some(&plan.head) {
            return Ok(refused(t(
                "이미 이 브랜치에 있음",
                "Already on this branch",
            )));
        }
        // (it reads the files whose time changed)
        let away = reader.not_here(repo, stop)?;
        if away > order.downloads {
            return Ok(End::AskDownload(away));
        }
        let (consent, commands) = judge(reader, repo, plan.brings.as_ref(), None, stop)?;
        if let Some(consent) = consent
            && order.once.as_ref() != Some(&consent.seal)
            && (consent.with.is_some() || !allowed(&consent.seal))
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let lock = repo.own.join("index.lock");
        if let Some(end) = locked(&lock) {
            return Ok(end);
        }
        let left = match &plan.brings {
            Some(_) => alone(reader, repo, stop)?,
            None => None,
        };
        let ran = self.run_with(&plan.args, &ENGLISH, progress)?;
        Ok(match after(reader, repo, &plan, to, ran, &commands) {
            End::Switched(done) => End::Switched(Box::new(Switched { left, ..*done })),
            end => end,
        })
    }
}

/// git tells of a file it could not write in words alone, and those are in
/// the user's language otherwise. (This goes before `LC_ALL` there.)
pub(crate) const ENGLISH: [(&str, &str); 1] = [("LANGUAGE", "en")];

/// What came of it. The hook after a switch runs when it is done, and git
/// ends as that does: only HEAD tells.
fn after(reader: &Reader, repo: &Repo, plan: &Plan, to: &To, ran: Ran, commands: &Commands) -> End {
    let done = ran.code == Some(0) && !ran.stopped;
    // git ends well also when it could not write a file
    let clean = done && !ran.tells(commands.only_git);
    let there = done || head(reader, repo).as_ref() == Some(&plan.head);
    // git leaves all as it was then
    let kept = ran.code == Some(1) && !ran.stopped;
    let ill = (!clean).then(|| not_done(&repo.own.join("index.lock"), ran, commands));
    match ill {
        Some(mut end) if !there => {
            if let End::Failed { said, .. } = &mut end {
                said.push(match kept {
                    true => t(
                        "바꾼 파일이나 git이 무시하는 파일을 덮어쓰게 되면 전환하지 않습니다. 바꾼 파일은 먼저 커밋하거나 stash 목록(s)에서 a로 넣으세요. 무시하는 파일은 stash에 들어가지 않으니 직접 옮기거나 지우세요.",
                        "There is no switch that would overwrite changed or ignored files. Commit changed files first, or put them away with a in the stashes (s). Ignored files do not go into a stash: move or delete them yourself.",
                    ),
                    false => t(
                        "파일은 이미 바뀌었을 수 있습니다. 변경 목록(g)을 보세요.",
                        "Files may have changed already: look at the changes (g).",
                    ),
                }
                .into());
            }
            end
        }
        ill => End::Switched(Box::new(Switched {
            name: String::from_utf8_lossy(short(&plan.head)).into_owned(),
            made: !matches!(to, To::Branch(branch) if !branch.remote),
            left: None,
            gone: Vec::new(),
            ill,
        })),
    }
}

/// (git refuses it in all of these.)
fn in_the_middle(doing: Doing) -> String {
    let what = crate::git_commit::doing_name(doing);
    crate::tr!(
        "{what} 중에는 전환하지 않습니다. 터미널에서 끝낸 뒤 하세요",
        "No switch in the middle of {what}. End that in a terminal first"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, reader_away, repo, write};
    use crate::gitstat::testgit::{alone, git};
    use std::time::Duration;

    const NEVER: Stop = &|| false;

    fn ask(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        cmd.envs(alone()).arg("-C").arg(dir);
        let out = cmd.args(args).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim_end().to_string()
    }

    fn on(dir: &Path) -> String {
        ask(dir, &["symbolic-ref", "HEAD"])
    }

    fn carry_with(r: &Reader, dir: &Path, order: &Order, yes: &dyn Fn(&Seal) -> bool) -> End {
        Writer::alone(Duration::from_secs(20)).carry_out(
            r,
            &|stop| r.open(dir, &|_| true, stop),
            order,
            yes,
            &Progress::default(),
        )
    }

    fn carry(dir: &Path, order: &Order, yes: bool) -> End {
        carry_with(&reader(), dir, order, &|_| yes)
    }

    /// The branch `name` as the list has it.
    fn branch(dir: &Path, name: &str) -> Branch {
        let r = reader();
        let repo = r.open(dir, &|_| true, NEVER).unwrap();
        let mut all = r.branches(&repo, NEVER).unwrap().items.into_iter();
        all.find(|b| b.name == name).expect(name)
    }

    fn to(dir: &Path, name: &str) -> Order {
        Order::switch(To::Branch(branch(dir, name)))
    }

    fn new(name: &str) -> Order {
        Order::switch(To::New(name.into()))
    }

    fn well(name: &str, made: bool) -> End {
        End::Switched(Box::new(Switched {
            name: name.into(),
            made,
            left: None,
            gone: Vec::new(),
            ill: None,
        }))
    }

    fn why(end: End) -> String {
        match end {
            End::Refused(why) => why,
            end => panic!("{end:?}"),
        }
    }

    /// `a` is `1` on `main` and `2` on `other`; `main` is checked out.
    fn two() -> Option<tempfile::TempDir> {
        let tmp = repo()?;
        let d = tmp.path();
        write(d, "a", "1\n");
        commit_all(d, "one");
        git(d, &["switch", "-q", "-c", "other"]);
        write(d, "a", "22\n");
        commit_all(d, "two");
        git(d, &["switch", "-q", "main"]);
        Some(tmp)
    }

    fn hook(at: &Path, name: &str, text: &str) {
        write(at, name, &format!("#!/bin/sh\n{text}\n"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let run = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(at.join(name), run).unwrap();
        }
    }

    #[test]
    fn a_branch_of_the_list_is_checked_out() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        // (a tag of the same name is not meant)
        git(d, &["tag", "other", "main"]);
        assert_eq!(carry(d, &to(d, "other"), false), well("other", false));
        assert_eq!(on(d), "refs/heads/other");
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap().trim(), "22");
    }

    #[test]
    fn a_new_branch_starts_here_and_keeps_the_changes() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        write(d, "a", "mine\n");
        assert_eq!(carry(d, &new("feat/한글"), false), well("feat/한글", true));
        assert_eq!(on(d), "refs/heads/feat/한글");
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "mine\n");
        // also before the first commit
        let Some(tmp) = repo() else { return };
        assert_eq!(carry(tmp.path(), &new("b"), false), well("b", true));
        assert_eq!(on(tmp.path()), "refs/heads/b");
    }

    #[test]
    fn a_name_that_git_reads_as_another_is_refused() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        git(d, &["switch", "-q", "other"]);
        git(d, &["switch", "-q", "main"]);
        // (`@{-1}` would be `other`)
        for name in [
            "-f", "--detach", "a b", "a..b", "@", "HEAD", "@{-1}", "x.lock",
        ] {
            assert!(why(carry(d, &new(name), true)).contains(name), "{name}");
        }
        assert!(why(carry(d, &new("other"), true)).contains("이미 있음"));
        assert_eq!(on(d), "refs/heads/main");
        assert_eq!(
            ask(d, &["branch", "--format=%(refname)"]).lines().count(),
            2
        );
        let mut odd = branch(d, "other");
        odd.refname = b"refs/heads/--detach".to_vec();
        assert!(refusal(&odd).is_some());
    }

    #[test]
    fn a_branch_in_use_or_moved_is_left() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        assert!(why(carry(d, &to(d, "main"), true)).contains("이미"));
        let seen = to(d, "other");
        git(d, &["branch", "-f", "other", "main"]);
        assert_eq!(carry(d, &seen, true), End::Moved(vec!["other".into()]));
        git(d, &["branch", "-D", "other"]);
        assert_eq!(carry(d, &seen, true), End::Moved(vec!["other".into()]));
        git(d, &["branch", "used"]);
        let away = tempfile::tempdir().unwrap();
        let tree = away.path().join("tree");
        git(
            d,
            &["worktree", "add", "-q", tree.to_str().unwrap(), "used"],
        );
        assert!(why(carry(d, &to(d, "used"), true)).contains("다른 작업 폴더"));
    }

    #[test]
    fn a_branch_of_a_remote_gets_one_that_follows_it() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        for (remote, what) in [("up", "main"), ("up/stream", "*")] {
            let fetch = format!("+refs/heads/{what}:refs/remotes/{remote}/{what}");
            git(d, &["config", &format!("remote.{remote}.url"), "/none"]);
            git(d, &["config", &format!("remote.{remote}.fetch"), &fetch]);
        }
        git(d, &["update-ref", "refs/remotes/up/stream/f/x", "other"]);
        git(d, &["update-ref", "refs/remotes/odd/y", "other"]);
        // (a tag has the short name)
        git(d, &["tag", "up/stream/f/x", "main"]);
        assert!(why(carry(d, &to(d, "odd/y"), true)).contains("원격"));
        assert_eq!(carry(d, &to(d, "up/stream/f/x"), false), well("f/x", true));
        assert_eq!(on(d), "refs/heads/f/x");
        assert_eq!(ask(d, &["config", "branch.f/x.remote"]), "up/stream");
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap().trim(), "22");
        // it is there now
        git(d, &["switch", "-q", "main"]);
        assert!(why(carry(d, &to(d, "up/stream/f/x"), true)).contains("이미 있음"));
    }

    #[test]
    fn changes_that_would_be_lost_keep_git_from_it() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        write(d, "a", "mine\n");
        match carry(d, &to(d, "other"), false) {
            End::Failed { said, .. } => {
                assert!(said.iter().any(|l| l.trim() == "a"), "{said:?}");
                assert!(said.last().unwrap().contains("stash"), "{said:?}");
            }
            end => panic!("{end:?}"),
        }
        assert_eq!(on(d), "refs/heads/main");
        assert_eq!(std::fs::read_to_string(d.join("a")).unwrap(), "mine\n");
    }

    #[test]
    fn nothing_in_the_middle_of_a_merge() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        let seen = to(d, "other");
        write(d, ".git/MERGE_HEAD", &ask(d, &["rev-parse", "other"]));
        for order in [seen, new("b")] {
            assert!(why(carry(d, &order, true)).contains("병합"));
        }
        assert_eq!(on(d), "refs/heads/main");
    }

    /// The switch is done when that hook runs, and git ends as it does.
    #[test]
    fn a_hook_that_fails_after_it_does_not_undo_it() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        hook(
            &d.join(".git/hooks"),
            "post-checkout",
            "echo no >&2; exit 3",
        );
        let order = to(d, "other");
        assert!(matches!(carry(d, &order, false), End::AskRun(_)));
        assert_eq!(on(d), "refs/heads/main");
        for (order, name) in [(order, "other"), (new("b"), "b")] {
            match carry(d, &order, true) {
                End::Switched(s) => {
                    assert_eq!(s.name, name);
                    assert!(matches!(s.ill, Some(End::Failed { .. })), "{:?}", s.ill);
                }
                end => panic!("{end:?}"),
            }
        }
        assert_eq!(on(d), "refs/heads/b");
    }

    /// Hooks in the work tree: git runs those of the branch it goes to.
    #[test]
    fn hooks_that_come_with_the_branch_are_asked_about() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        git(d, &["config", "core.hooksPath", "tools/hk"]);
        let ran = d.join(".git/ran");
        git(d, &["switch", "-q", "other"]);
        hook(&d.join("tools/hk"), "post-checkout", "echo x > .git/ran");
        commit_all(d, "hooks");
        git(d, &["update-index", "--chmod=+x", "tools/hk/post-checkout"]);
        git(d, &["commit", "-q", "--allow-empty", "-m", "may run"]);
        git(d, &["-c", "core.hooksPath=/none", "switch", "-q", "main"]);
        let _ = std::fs::remove_file(&ran);
        // here there is none, and what `judge` sees asks for nothing
        let order = to(d, "other");
        for _ in 0..2 {
            // (a yes that is kept does not count)
            match carry(d, &order, true) {
                End::AskRun(c) => assert!(c.hooks.is_empty() && c.with.is_some()),
                end => panic!("{end:?}"),
            }
        }
        assert!(!ran.exists());
        assert_eq!(on(d), "refs/heads/main");
        // a new branch writes no file
        assert_eq!(carry(d, &new("b"), false), well("b", true));
        assert_eq!(
            carry(d, &once(d, order, false), false),
            well("other", false)
        );
        assert!(ran.exists());
        // back again: they are here, and that commit may have others
        let back = once(d, to(d, "main"), false);
        assert_eq!(carry(d, &back, false), well("main", false));
    }

    /// `order` with the yes for this once.
    fn once(d: &Path, order: Order, yes: bool) -> Order {
        match carry(d, &order, yes) {
            End::AskRun(c) => Order {
                once: Some(c.seal),
                ..order
            },
            end => panic!("{end:?}"),
        }
    }

    /// What git writes is not what a comparison of the two commits says.
    #[test]
    fn hooks_that_a_comparison_does_not_show_are_asked_about() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        git(d, &["config", "core.hooksPath", "hk"]);
        let asks = |name: &str| match carry(d, &to(d, name), true) {
            End::AskRun(c) => assert!(c.with.is_some()),
            end => panic!("{end:?}"),
        };
        // a commit that another one stands in for
        git(
            d,
            &["-c", "core.hooksPath=/none", "switch", "-q", "-c", "evil"],
        );
        hook(&d.join("hk"), "post-checkout", "echo x > .git/ran");
        commit_all(d, "hooks");
        git(d, &["-c", "core.hooksPath=/none", "switch", "-q", "main"]);
        git(d, &["replace", "other", "evil"]);
        asks("other");
        git(d, &["replace", "-d", "other"]);
        // no index: git writes every file anew
        git(d, &["branch", "same"]);
        std::fs::remove_file(d.join(".git/index")).unwrap();
        asks("same");
    }

    #[test]
    fn where_the_hooks_lie() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        // (as git writes it, without the `\\\\?\\` of Windows)
        let base = PathBuf::from(crate::props::strip_verbatim(base.to_str().unwrap()));
        let (top, other) = (base.join("r"), base.join("hooks"));
        for dir in [&top.join(".git/hooks"), &top.join("hk"), &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        write(&top, ".git/hooks/pre-commit", "x");
        for no in [&top.join(".git/hooks"), &top.join(".git/new"), &other] {
            assert!(!hooks_change(no, &top), "{no:?}");
        }
        assert!(!hooks_change(&base.join("new"), &top));
        for yes in [
            "hk",
            "x/y",
            "",
            "x/../.git/hooks",
            "sub/.git/hk",
            "훅",
            "hk/",
        ] {
            assert!(hooks_change(&top.join(yes), &top), "{yes}");
        }
        // a folder in no place that is the same for git
        #[cfg(target_os = "linux")]
        assert!(hooks_change(Path::new("/proc/self/cwd/hk"), &top));
        // (a short name of Windows, of a folder that is not there yet)
        assert!(hooks_change(&top.join("toolsf~1"), &top));
        #[cfg(windows)]
        assert!(!hooks_change(&base.join("R/.GIT/hooks"), &top));
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let git = top.join(".git");
            // a link to a folder, to none, and through others
            symlink(top.join("hk"), git.join("linked")).unwrap();
            symlink("../later", git.join("dangling")).unwrap();
            symlink("r/later", base.join("one")).unwrap();
            symlink("one", base.join("two")).unwrap();
            symlink("loop", base.join("loop")).unwrap();
            #[cfg(target_os = "linux")]
            {
                symlink("/proc/self/cwd/later", git.join("cwd")).unwrap();
                assert!(hooks_change(&git.join("cwd"), &top));
            }
            for yes in [".git/linked", ".git/dangling"] {
                assert!(hooks_change(&top.join(yes), &top), "{yes}");
            }
            for yes in ["two", "loop", "way/new"] {
                let _ = symlink(&top, base.join("way"));
                assert!(hooks_change(&base.join(yes), &top), "{yes}");
            }
            assert!(!hooks_change(&base.join("way/.git/hooks"), &top));
            // out of the work tree again: the link is a file of it
            symlink(&other, top.join("out")).unwrap();
            assert!(hooks_change(&top.join("out"), &top));
            // one hook alone, also one that is not there yet
            symlink("../r/later", other.join("pre-commit")).unwrap();
            assert!(hooks_change(&other, &top));
        }
    }

    /// The names in the question are those of the other branch.
    #[test]
    fn the_hooks_that_the_commit_has_are_named() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        git(d, &["switch", "-q", "other"]);
        write(d, "tools/hk/post-checkout", "x");
        write(d, "tools/hk/pre-commit.sample", "x");
        write(d, "tools/hk/lib/more", "x");
        commit_all(d, "hooks");
        git(d, &["switch", "-q", "main"]);
        git(d, &["branch", "none"]);
        git(d, &["config", "core.hooksPath", "tools/hk"]);
        hook(&d.join("tools/hk"), "pre-push", "exit 0");
        let asked = |name: &str| match carry(d, &to(d, name), true) {
            End::AskRun(c) => (c.with.unwrap().hooks, c.hooks),
            end => panic!("{end:?}"),
        };
        let now = vec!["pre-push".to_string()];
        let names = |names: &[&str]| Some(names.iter().map(|n| n.to_string()).collect::<Vec<_>>());
        assert_eq!(asked("other"), (names(&["post-checkout"]), now.clone()));
        assert_eq!(asked("none"), (names(&[]), now));
        // also those of a commit that stands in for it
        git(d, &["replace", "none", "other"]);
        assert_eq!(asked("none").0, names(&["post-checkout"]));
        // spelled in another way, which may be the same folder here
        let at = |path: &str| {
            let reader = reader();
            let repo = reader.open(d, &|_| true, NEVER).unwrap();
            let id = Oid::parse(ask(d, &["rev-parse", "other"]).as_bytes()).unwrap();
            hooks_of(&reader, &repo, &id, &repo.top.join(path), NEVER).unwrap()
        };
        assert_eq!(at("tools/hk"), names(&["post-checkout"]));
        assert_eq!(at("tools/none"), names(&[]));
        assert_eq!(at("nowhere/none"), names(&[]));
        for path in [
            "Tools/hk",
            "tools/HK",
            "tools/훅",
            "TOOLS~1/hk",
            "",
            ".git/hooks",
        ] {
            assert_eq!(at(path), None, "{path}");
        }
        #[cfg(unix)]
        {
            let link = d.join("tools/hk/post-checkout");
            std::os::unix::fs::symlink("../../b", link).unwrap();
            assert_eq!(at("tools/hk"), None);
        }
    }

    #[test]
    fn a_folder_that_is_a_file_now_is_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        write(d, "here/x", "1");
        write(d, "sub", "1");
        assert_eq!(missing(&d.join("here")), None);
        assert_eq!(missing(&d.join("here/a/b")), Some(d.join("here/a")));
        for dir in ["sub", "sub/x", "sub/x/y"] {
            assert_eq!(missing(&d.join(dir)), Some(d.join("sub")), "{dir}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("here", d.join("link")).unwrap();
            assert_eq!(missing(&d.join("link")), None);
        }
    }

    /// `/proc/self/cwd` is the repository for git only: hdir would find no
    /// hook there, and ask nothing.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_hook_by_way_of_proc_does_not_run_in_a_switch() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        git(d, &["switch", "-q", "other"]);
        hook(&d.join("hk"), "post-checkout", "echo x > .git/ran");
        commit_all(d, "hooks");
        git(d, &["switch", "-q", "main"]);
        git(d, &["config", "core.hooksPath", "/proc/self/cwd/hk"]);
        for order in [to(d, "other"), new("b")] {
            // (also with a yes to everything)
            let end = carry(d, &order, true);
            assert!(matches!(end, End::Trouble(Trouble::Unsure(_))), "{end:?}");
        }
        assert!(!d.join(".git/ran").exists());
        assert_eq!(on(d), "refs/heads/main");
        // git itself runs it: the bait works
        git(d, &["switch", "-q", "other"]);
        assert!(d.join(".git/ran").exists());
    }

    /// Wherever it seems to be: other spellings of a path lead there too.
    #[test]
    fn a_hooks_folder_that_the_repository_names_is_always_asked_about() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        let away = tempfile::tempdir().unwrap();
        let away = away.path().to_string_lossy().replace('\\', "/");
        git(d, &["config", "core.hooksPath", &away]);
        match carry(d, &to(d, "other"), true) {
            End::AskRun(c) => assert!(c.with.is_some()),
            end => panic!("{end:?}"),
        }
        // the user's own for every repository is not
        git(d, &["config", "--unset", "core.hooksPath"]);
        let own = tempfile::tempdir().unwrap();
        let config = own.path().join("config");
        std::fs::write(&config, format!("[core]\n\thooksPath = {away}\n")).unwrap();
        let r = crate::git_run::testrepo::reader_with(&config);
        let order = to(d, "other");
        assert_eq!(carry_with(&r, d, &order, &|_| false), well("other", false));
    }

    /// What git says is read, so it is asked to say it in English.
    #[test]
    fn git_speaks_english_in_a_switch() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        hook(
            &d.join(".git/hooks"),
            "post-checkout",
            "echo $LANGUAGE > .git/said",
        );
        assert_eq!(carry(d, &to(d, "other"), true), well("other", false));
        let said = std::fs::read_to_string(d.join(".git/said")).unwrap();
        assert_eq!(said.trim(), "en");
    }

    /// Not only the files that git tracks are the user's.
    #[test]
    fn an_ignored_file_is_not_written_over() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        git(d, &["switch", "-q", "other"]);
        write(d, ".env", "theirs\n");
        commit_all(d, "env");
        git(d, &["switch", "-q", "main"]);
        write(d, ".git/info/exclude", ".env\n");
        write(d, ".env", "mine\n");
        assert!(matches!(
            carry(d, &to(d, "other"), false),
            End::Failed { .. }
        ));
        assert_eq!(on(d), "refs/heads/main");
        assert_eq!(std::fs::read_to_string(d.join(".env")).unwrap(), "mine\n");
    }

    #[test]
    fn a_commit_that_no_branch_has_is_told_when_it_is_left() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        let left = |end: End| match end {
            End::Switched(done) => done
                .left
                .map(|(oid, sure)| (oid.as_str().to_string(), sure)),
            end => panic!("{end:?}"),
        };
        git(d, &["switch", "-q", "--detach"]);
        assert_eq!(left(carry(d, &to(d, "other"), false)), None);
        git(d, &["switch", "-q", "--detach"]);
        git(d, &["commit", "-q", "--allow-empty", "-m", "lost"]);
        let lost = ask(d, &["rev-parse", "HEAD"]);
        assert_eq!(left(carry(d, &to(d, "main"), false)), Some((lost, true)));
    }

    /// git ends well when it could not take a file away.
    #[cfg(unix)]
    #[test]
    fn a_file_that_git_could_not_write_is_told() {
        use std::os::unix::fs::PermissionsExt;
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        write(d, "dir/f", "1\n");
        commit_all(d, "f");
        git(d, &["switch", "-q", "-c", "third"]);
        write(d, "dir/f", "333\n");
        commit_all(d, "f3");
        git(d, &["switch", "-q", "main"]);
        let mode = |m| std::fs::Permissions::from_mode(m);
        std::fs::set_permissions(d.join("dir"), mode(0o555)).unwrap();
        // (root may write all the same)
        let root = std::fs::write(d.join("dir/probe"), "").is_ok();
        let end = carry(d, &to(d, "third"), false);
        std::fs::set_permissions(d.join("dir"), mode(0o755)).unwrap();
        if root {
            return;
        }
        match end {
            End::Switched(done) => {
                assert!(matches!(done.ill, Some(End::Failed { .. })), "{done:?}")
            }
            end => panic!("{end:?}"),
        }
    }

    /// The settings of a submodule are its own, and nobody asked about them.
    #[test]
    fn a_submodule_runs_nothing_of_its_own() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        let sub = d.join("sub");
        std::fs::create_dir(&sub).unwrap();
        git(&sub, &["init", "-q", "-b", "main"]);
        write(&sub, "s", "1\n");
        commit_all(&sub, "one");
        commit_all(d, "with sub");
        git(d, &["switch", "-q", "-c", "third"]);
        write(d, "a", "333\n");
        commit_all(d, "three");
        git(d, &["switch", "-q", "main"]);
        let bait = d.join(".git/bait");
        hook(
            &d.join(".git"),
            "f.sh",
            "echo x > \"$(dirname \"$0\")/bait\"",
        );
        let program = d.join(".git/f.sh").to_string_lossy().replace('\\', "/");
        git(&sub, &["config", "core.fsmonitor", &program]);
        // (git asks it only when it has to look at a file again)
        let touch = || {
            write(&sub, "s", "2\n");
            let _ = std::fs::remove_file(&bait);
        };
        touch();
        git(d, &["switch", "third"]);
        assert!(bait.exists(), "the bait does not work");
        touch();
        assert_eq!(carry(d, &to(d, "main"), false), well("main", false));
        assert!(!bait.exists());
        touch();
        assert_eq!(carry(d, &new("b"), false), well("b", true));
        assert!(!bait.exists());
    }

    #[test]
    fn files_that_are_not_here_are_asked_about() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        let r = reader_away("a");
        let mut order = to(d, "other");
        assert_eq!(carry_with(&r, d, &order, &|_| true), End::AskDownload(1));
        order.downloads = 1;
        assert_eq!(carry_with(&r, d, &order, &|_| true), well("other", false));
    }
}
