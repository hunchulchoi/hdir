//! Another branch for the Git pane, or a new one (HDIR-329, `docs/git.md`
//! §5). Two things differ from the other writes: the submodules' own programs
//! are kept from running by how git is called, and hooks that lie in the work
//! tree are those of the other branch when git runs them.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use crate::git::{self, Branch, Oid};
use crate::git_do::{Allowed, End, Order, Progress, Ran, Verb, Writer, locked, not_done};
use crate::git_run::{Doing, PLAIN, Reader, Repo, Stop, Trouble};
use crate::git_trust::Seal;
use crate::git_write::{self, Commands, Consent};
use crate::i18n::t;
use crate::platform::{os_bytes, os_from_bytes};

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
    /// git did not end well all the same: a hook after it failed, or it was
    /// stopped there.
    pub ill: Option<End>,
}

/// What git is to do.
struct Plan {
    /// The whole name HEAD is to have then.
    head: Vec<u8>,
    /// The commit whose files come, when that is known to be another one.
    brings: Option<Oid>,
    args: Vec<OsString>,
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
fn at(reader: &Reader, repo: &Repo, name: &[u8], stop: Stop) -> Result<Option<Oid>, Trouble> {
    match reader.ok(&git::ref_args(&repo.top, name), PLAIN, stop) {
        Err(Trouble::Failed(_)) => Ok(None),
        done => Ok(Oid::parse(
            done?.out.split(|b| *b == b' ').next().unwrap_or_default(),
        )),
    }
}

/// The whole name of the branch HEAD is on; `None`: on none, or not known.
fn head(reader: &Reader, repo: &Repo) -> Option<Vec<u8>> {
    let done = reader.ok(&git::on_branch_args(&repo.top), PLAIN, &|| false);
    Some(done.ok()?.out.trim_ascii_end().to_vec())
}

/// `Err`: why not.
fn plan(reader: &Reader, repo: &Repo, to: &To, stop: Stop) -> Result<Result<Plan, End>, Trouble> {
    let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
    // With `-q` git does not look into the submodules for its report: their
    // own settings would run programs nobody was asked about (measured).
    args.extend(["switch", "-q", "--no-guess", "--no-recurse-submodules"].map(OsString::from));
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

/// `path` with its links followed, as far as it is there.
fn real(path: &Path) -> PathBuf {
    let there = path.ancestors().find_map(|p| p.canonicalize().ok());
    there.unwrap_or_else(|| path.to_path_buf())
}

fn is_link(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_symlink())
}

/// Where the hooks are in the work tree.
#[derive(Debug, PartialEq, Eq)]
enum Lies {
    Outside,
    /// In this folder, which no link leads to.
    In(PathBuf),
    /// Somewhere that a commit may change.
    Somewhere,
}

fn lies(at: &Path, top: &Path) -> Lies {
    // a link is the way into the work tree, or a file of it
    let linked = std::fs::read_dir(at).is_ok_and(|all| all.flatten().any(|e| is_link(&e.path())));
    if linked {
        return Lies::Somewhere;
    }
    let Ok(rel) = at.strip_prefix(top) else {
        return match real(at).starts_with(real(top)) {
            true => Lies::Somewhere,
            false => Lies::Outside,
        };
    };
    let mut path = top.to_path_buf();
    for part in rel.components() {
        path.push(part);
        if !matches!(part, Component::Normal(_)) || is_link(&path) {
            return Lies::Somewhere;
        }
    }
    let mut parts = rel.components().map(|c| c.as_os_str());
    // git puts nothing of a commit there
    if parts.any(|c| c.eq_ignore_ascii_case(".git")) {
        return Lies::Outside;
    }
    // (another spelling of a name can be the same file: of ASCII only the
    // case, which is not looked at)
    match rel.to_str() {
        Some(rel) if !rel.is_empty() && rel.is_ascii() => Lies::In(rel.into()),
        _ => Lies::Somewhere,
    }
}

/// Would the hooks in the folder `at` be others with the files of `new`?
fn other_hooks(
    reader: &Reader,
    repo: &Repo,
    at: &Path,
    new: &Oid,
    stop: Stop,
) -> Result<bool, Trouble> {
    let folder = match lies(at, &repo.top) {
        Lies::Outside => return Ok(false),
        Lies::Somewhere => return Ok(true),
        Lies::In(folder) => folder,
    };
    let old = match reader.ok(&git::head_args(&repo.top), PLAIN, stop) {
        // (no commit yet)
        Err(Trouble::Failed(_)) => return Ok(true),
        done => Oid::parse(done?.out.split(|b| *b == b'\n').next().unwrap_or_default()),
    };
    let Some(old) = old else {
        return Ok(true);
    };
    let parts = folder.components().map(|c| os_bytes(c.as_os_str()));
    let parts: Vec<_> = parts.map(|p| p.to_ascii_lowercase()).collect();
    let args = git::between_args(&repo.top, &old, new, &parts[0]);
    let done = reader.ok(&args, PLAIN, stop)?;
    // below the folder, or in place of one that it is in
    let touches = |path: &[u8]| {
        let path = path.to_ascii_lowercase();
        path.split(|b| *b == b'/')
            .zip(&parts)
            .all(|(a, b)| a == &b[..])
    };
    let mut paths = done.out.split(|b| *b == 0).filter(|p| !p.is_empty());
    Ok(done.truncated || paths.any(touches))
}

/// What to ask about, as [`git_write::judge`] says it. Hooks that come with
/// the files of `new` cannot be shown before: the yes is for that commit,
/// whose content never changes.
fn judge(
    reader: &Reader,
    repo: &Repo,
    new: Option<&Oid>,
    stop: Stop,
) -> Result<(Option<Consent>, Commands), Trouble> {
    let (consent, mut commands) = git_write::judge(reader, repo, stop)?;
    let (Some(new), Some(at)) = (new, commands.hooks_at.clone()) else {
        return Ok((consent, commands));
    };
    if !other_hooks(reader, repo, &at, new, stop)? {
        return Ok((consent, commands));
    }
    commands.only_git = false;
    let mut consent = consent.unwrap_or_else(|| Consent {
        own: repo.own.clone(),
        seal: Seal::of_write(&repo.own, &[], &at, &[]),
        hooks_at: at,
        hooks: Vec::new(),
        settings: Vec::new(),
        with: None,
    });
    consent.seal = consent.seal.with(new.as_str());
    consent.with = Some(new.short().into());
    Ok((Some(consent), commands))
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
        let (consent, commands) = judge(reader, repo, plan.brings.as_ref(), stop)?;
        if let Some(consent) = consent
            && !allowed(&consent.seal)
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let lock = repo.own.join("index.lock");
        if let Some(end) = locked(&lock) {
            return Ok(end);
        }
        let ran = self.run(&plan.args, progress)?;
        Ok(after(reader, repo, &plan, to, ran, &commands))
    }
}

/// What came of it. The hook after a switch runs when it is done, and git
/// ends as that does: only HEAD tells.
fn after(reader: &Reader, repo: &Repo, plan: &Plan, to: &To, ran: Ran, commands: &Commands) -> End {
    let clean = ran.code == Some(0) && !ran.stopped;
    let there = clean || head(reader, repo).as_ref() == Some(&plan.head);
    // git leaves all as it was then
    let kept = ran.code == Some(1) && !ran.stopped;
    let ill = (!clean).then(|| not_done(&repo.own.join("index.lock"), ran, commands));
    match ill {
        Some(mut end) if !there => {
            if kept && let End::Failed { said, .. } = &mut end {
                said.push(
                    t(
                        "바꾼 파일을 덮어쓰게 되면 git이 전환하지 않습니다. 먼저 커밋하거나 터미널에서 git stash 하세요.",
                        "git does not switch when that would overwrite changed files. Commit them first, or use git stash in a terminal.",
                    )
                    .into(),
                );
            }
            end
        }
        ill => End::Switched(Box::new(Switched {
            name: String::from_utf8_lossy(short(&plan.head)).into_owned(),
            made: !matches!(to, To::Branch(branch) if !branch.remote),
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
        git(d, &["branch", "same"]);
        git(d, &["switch", "-q", "other"]);
        hook(&d.join("tools/hk"), "post-checkout", "echo x > .git/ran");
        commit_all(d, "hooks");
        git(d, &["update-index", "--chmod=+x", "tools/hk/post-checkout"]);
        git(d, &["commit", "-q", "--allow-empty", "-m", "may run"]);
        git(d, &["branch", "-f", "same2", "other"]);
        git(d, &["-c", "core.hooksPath=/none", "switch", "-q", "main"]);
        let _ = std::fs::remove_file(&ran);
        // here there is none, and what `judge` sees asks for nothing
        let asked = match carry(d, &to(d, "other"), false) {
            End::AskRun(consent) => *consent,
            end => panic!("{end:?}"),
        };
        assert!(asked.hooks.is_empty() && asked.with.is_some());
        assert!(!ran.exists());
        assert_eq!(on(d), "refs/heads/main");
        // the same files bring no others, nor does a new branch
        assert_eq!(carry(d, &to(d, "same"), false), well("same", false));
        // a yes is for that commit: it is not asked for ever
        let r = reader();
        let end = carry_with(&r, d, &to(d, "other"), &|seal| *seal == asked.seal);
        assert_eq!(end, well("other", false));
        assert!(ran.exists());
        // now they are here, and are asked about as they are
        match carry(d, &to(d, "same2"), false) {
            End::AskRun(c) => assert!(c.with.is_none() && c.hooks == ["post-checkout"]),
            end => panic!("{end:?}"),
        }
        // and going back takes them away
        match carry(d, &to(d, "main"), false) {
            End::AskRun(c) => assert!(c.with.is_some()),
            end => panic!("{end:?}"),
        }
    }

    #[test]
    fn where_the_hooks_lie() {
        let tmp = tempfile::tempdir().unwrap();
        let top = tmp.path().canonicalize().unwrap().join("r");
        let other = top.parent().unwrap().join("hooks");
        for dir in [&top.join(".git/hooks"), &top.join("hk"), &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        assert_eq!(lies(&top.join(".git/hooks"), &top), Lies::Outside);
        assert_eq!(lies(&other, &top), Lies::Outside);
        assert_eq!(lies(&top.join("hk"), &top), Lies::In("hk".into()));
        // (not there yet)
        assert_eq!(lies(&top.join("x/y"), &top), Lies::In("x/y".into()));
        assert_eq!(lies(&top, &top), Lies::Somewhere);
        assert_eq!(lies(&top.join("훅"), &top), Lies::Somewhere);
        #[cfg(unix)]
        {
            assert_eq!(lies(&top.join("x/../hk"), &top), Lies::Somewhere);
            use std::os::unix::fs::symlink;
            symlink(top.join("hk"), top.join(".git/linked")).unwrap();
            assert_eq!(lies(&top.join(".git/linked"), &top), Lies::Somewhere);
            symlink(&top, top.parent().unwrap().join("way")).unwrap();
            let way = top.parent().unwrap().join("way/new");
            assert_eq!(lies(&way, &top), Lies::Somewhere);
            symlink("../../hk/pre-commit", top.join(".git/hooks/pre-commit")).unwrap();
            assert_eq!(lies(&top.join(".git/hooks"), &top), Lies::Somewhere);
        }
    }

    /// A file in place of a folder that the hooks are in changes them too.
    #[test]
    fn a_folder_above_the_hooks_that_changes_counts() {
        let Some(tmp) = two() else { return };
        let d = tmp.path();
        let commit = |file: &str| {
            git(d, &["switch", "-q", "-C", "x", "main"]);
            write(d, file, "1\n");
            commit_all(d, "x");
            let oid = Oid::parse(ask(d, &["rev-parse", "x"]).as_bytes()).unwrap();
            git(d, &["switch", "-q", "main"]);
            let r = reader();
            let repo = r.open(d, &|_| true, NEVER).unwrap();
            let at = repo.top.join("tools/hk");
            other_hooks(&r, &repo, &at, &oid, NEVER).unwrap()
        };
        assert!(commit("tools"));
        assert!(commit("tools/hk"));
        assert!(commit("tools/hk/pre-commit"));
        assert!(commit("Tools/HK/pre-commit"));
        assert!(!commit("tools/b"));
        assert!(!commit("tools2/hk/x"));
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
