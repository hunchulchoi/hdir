//! Fetching for the Git pane, and going on to what came (HDIR-329,
//! `docs/git.md` §6). `git pull` is not used: it runs what the name of a
//! remote says. A pull is two orders here: the fetch has the terminal, and
//! the merge writes files as a switch does.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::git::{self, Oid};
use crate::git_commit::{Place, doing_name};
use crate::git_do::{Allowed, End, Order, Progress, Verb, Writer, locked, not_done};
use crate::git_push::{self, last, no_talk};
use crate::git_run::{PLAIN, Reader, Repo, Stop, Trouble};
use crate::git_switch::{self, ENGLISH};
use crate::git_write;
use crate::gitstat::{self, Setting};
use crate::i18n::t;

/// What the user asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Fetch {
    /// The remote that was picked, where the settings name none.
    pub remote: Option<String>,
    /// Only what the branch follows, to go on to it after.
    pub pull: bool,
    pub place: Place,
}

/// The branch goes on to a commit that has all of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    /// The whole name of the branch HEAD is on.
    pub branch: Vec<u8>,
    /// Where it was when this was found out.
    pub from: Oid,
    pub to: Oid,
    /// To show: the branch it came from, `origin/main`.
    pub name: String,
    pub count: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Fetched {
    pub remote: String,
    /// So many commits are there that the branch does not have; `None`: it
    /// follows none, or that is not known.
    pub behind: Option<usize>,
    /// What a pull does next.
    pub next: Option<Merge>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Merged {
    pub branch: String,
    pub name: String,
    pub count: usize,
    /// Folders of the panels that are not there any more.
    pub gone: Vec<PathBuf>,
    /// See [`git_switch::Switched::ill`].
    pub ill: Option<End>,
}

impl Order {
    pub fn fetch(fetch: Fetch) -> Order {
        Order {
            fetch: Some(fetch),
            ..Order::of(Verb::Fetch)
        }
    }

    pub fn merge(merge: Merge) -> Order {
        Order {
            merge: Some(merge),
            ..Order::of(Verb::Merge)
        }
    }
}

/// Where to fetch from by the settings.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    /// `branch`: for a pull, the whole name of that one there.
    Remote {
        name: String,
        branch: Option<String>,
    },
    Ask(Vec<String>),
}

/// Is `name` one branch, and no pattern or pair? It comes from the settings
/// and goes into a command, where `a:b` would write `b` here.
fn is_a_branch(name: &str) -> bool {
    let odd = |c: char| c.is_control() || " ~^:?*[\\".contains(c);
    name.strip_prefix("refs/heads/")
        .is_some_and(|short| !short.is_empty())
        && !name.contains(odd)
        && !name.contains("..")
        && !name.contains("@{")
}

/// Does a fetch by `spec` write anything here but what is known of a remote?
/// It would write over the branches or tags of the user, and prune them.
fn writes_elsewhere(spec: &str) -> bool {
    let to = spec.rsplit_once(':').map_or("", |(_, to)| to);
    !to.is_empty() && !to.starts_with("refs/remotes/")
}

/// `branch` without `refs/heads/`, the one HEAD is on. `Err`: why not.
fn source(settings: &[Setting], branch: Option<&str>, fetch: &Fetch) -> Result<Source, String> {
    let of = |what: &str| branch.and_then(|b| last(settings, &format!("branch.{b}.{what}")));
    let mut names = git_push::names(settings);
    let remote = of("remote");
    let unusable = || {
        t(
            "이 브랜치의 설정이 가리키는 원격을 여기서 쓸 수 없습니다. 터미널에서 하세요",
            "The settings of this branch lead to no remote that can be used here. Use a terminal",
        )
        .to_string()
    };
    let (name, from) = if fetch.pull {
        let Some(branch) = branch else {
            return Err(t(
                "브랜치에 있지 않아 pull하지 않음",
                "No pull: HEAD is on no branch",
            )
            .into());
        };
        let key = format!("branch.{branch}.merge");
        let all = settings.iter().filter(|s| s.key == key.as_bytes()).count();
        let (Some(name), Some(from)) = (remote, of("merge")) else {
            return Err(t(
                "이 브랜치가 따라가는 원격 브랜치가 없음: 먼저 push하거나 git branch --set-upstream-to로 정하세요",
                "This branch follows none of a remote: push it first, or set one with git branch --set-upstream-to",
            )
            .into());
        };
        if !names.contains(&name) || all != 1 || !is_a_branch(&from) {
            return Err(unusable());
        }
        (name, Some(from))
    } else {
        let set = remote.filter(|name| name != ".");
        let name = match fetch.remote.clone().or(set) {
            Some(name) if !names.contains(&name) => return Err(unusable()),
            Some(name) => name,
            // (each is a button)
            None if names.len() > 6 => {
                return Err(t(
                    "원격이 너무 많음: 터미널에서 하세요",
                    "Too many remotes: use a terminal",
                )
                .into());
            }
            None if names.len() > 1 => return Ok(Source::Ask(names)),
            None => names.pop().ok_or_else(|| {
                t(
                    "원격이 없음 (git remote add)",
                    "There is no remote (git remote add)",
                )
                .to_string()
            })?,
        };
        (name, None)
    };
    if last(settings, &format!("remote.{name}.vcs")).is_some() {
        return Err(crate::tr!(
            "원격 {name}은(는) 다른 프로그램으로 받는 것이라 여기서 쓰지 않습니다. 터미널에서 하세요",
            "Another program fetches from the remote {name}, so it is not used here. Use a terminal"
        ));
    }
    let key = format!("remote.{name}.fetch");
    let mut specs = settings.iter().filter(|s| s.key == key.as_bytes());
    if specs.any(|s| writes_elsewhere(&String::from_utf8_lossy(s.value.as_deref().unwrap_or(b":"))))
    {
        return Err(crate::tr!(
            "원격 {name}의 설정(remote.{name}.fetch)이 여기 브랜치나 태그를 덮어쓸 수 있어 받지 않습니다. 터미널에서 하세요",
            "The settings of {name} (remote.{name}.fetch) could write over branches or tags here, so nothing is fetched. Use a terminal"
        ));
    }
    Ok(Source::Remote { name, branch: from })
}

fn refused<T>(why: &str) -> Result<Result<T, End>, Trouble> {
    Ok(Err(End::Refused(why.into())))
}

fn count(reader: &Reader, repo: &Repo, words: &[&str], stop: Stop) -> Result<usize, Trouble> {
    let mut all = vec!["rev-list", "--count"];
    all.extend(words);
    all.push("--");
    let done = reader.ok(&git::ask_args(&repo.top, &all), PLAIN, stop)?;
    let text = String::from_utf8_lossy(&done.out);
    let odd = |_| Trouble::Failed(format!("rev-list: {}", text.trim()));
    text.trim().parse().map_err(odd)
}

/// What to fetch.
struct Plan {
    /// The whole name of the branch, and where it is.
    head: Option<(Vec<u8>, Oid)>,
    remote: String,
    branch: Option<String>,
    addresses: Vec<String>,
}

fn plan(
    reader: &Reader,
    repo: &Repo,
    fetch: &Fetch,
    stop: Stop,
) -> Result<Result<Plan, End>, Trouble> {
    let on = git_switch::head(reader, repo);
    let head = match on {
        Some(on) => git_switch::at(reader, repo, &on, stop)?.map(|oid| (on, oid)),
        None => None,
    };
    if fetch.pull && head.is_none() {
        return refused(t(
            "커밋이 있는 브랜치에 있지 않아 pull하지 않음",
            "No pull: HEAD is on no branch that has a commit",
        ));
    }
    let short = head.as_ref().and_then(|(name, _)| {
        let name = name.strip_prefix(b"refs/heads/")?;
        std::str::from_utf8(name).ok()
    });
    let done = reader.ok(&gitstat::settings_args(&repo.top), PLAIN, stop)?;
    if done.truncated {
        return refused(t("git 설정이 너무 많음", "Too many git settings"));
    }
    let settings = gitstat::settings(&done.out);
    let (remote, branch) = match source(&settings, short, fetch) {
        Ok(Source::Remote { name, branch }) => (name, branch),
        Ok(Source::Ask(names)) => return Ok(Err(End::AskRemote(names))),
        Err(why) => return refused(&why),
    };
    let hidden = || {
        refused(t(
            "원격의 주소를 읽을 수 없어 받지 않습니다. 터미널에서 하세요",
            "The address of the remote cannot be read, so nothing is fetched. Use a terminal",
        ))
    };
    let ask = ["remote", "get-url", "--all", "--", &remote];
    let done = match reader.ok(&git::ask_args(&repo.top, &ask), PLAIN, stop) {
        // (why may have the address in it)
        Err(Trouble::Failed(_)) => return hidden(),
        done => done?,
    };
    let Ok(text) = std::str::from_utf8(&done.out) else {
        return hidden();
    };
    let addresses: Vec<String> = text.lines().map(String::from).collect();
    // (git fetches from the first; one with a line end in it is in two here,
    // and the first part of it is judged as the whole is)
    let Some(first) = addresses.first() else {
        return hidden();
    };
    if let Err(why) = git_push::kind(first) {
        return refused(&why);
    }
    Ok(Ok(Plan {
        head,
        remote,
        branch,
        addresses,
    }))
}

impl Writer {
    pub(crate) fn try_fetch(
        &self,
        reader: &Reader,
        repo: &Repo,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        let fetch = order.fetch.clone().unwrap_or_default();
        if let Some(doing) = repo.doing().filter(|_| fetch.pull) {
            let what = doing_name(doing);
            return Ok(End::Refused(crate::tr!(
                "{what} 중에는 pull하지 않습니다. 터미널에서 끝낸 뒤 하세요",
                "No pull in the middle of {what}. End that in a terminal first"
            )));
        }
        let plan = match plan(reader, repo, &fetch, stop)? {
            Ok(plan) => plan,
            Err(end) => return Ok(end),
        };
        let (consent, commands) = git_write::judge(reader, repo, stop)?;
        if let Some(consent) = consent
            && !allowed(&consent.seal)
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
        // (`fetch.pruneTags` takes away the tags that only the user has)
        let options = ["fetch", "--no-recurse-submodules", "--no-prune-tags", "--"];
        args.extend(options.map(OsString::from));
        args.push((&plan.remote).into());
        args.extend(plan.branch.iter().map(OsString::from));
        let mut ran = match fetch.place {
            Place::Worker => return Ok(End::Sign),
            Place::Terminal => self.in_terminal(&args, progress, false)?,
            Place::NoTerminal => self.run_with(&args, &ENGLISH, progress)?,
        };
        if !ran.started {
            let why = t("멈춤: 받지 않음", "Stopped: nothing was fetched");
            return Ok(End::Refused(why.into()));
        }
        if ran.code != Some(0) || ran.stopped {
            let mut secrets = git_push::secrets(plan.addresses.iter());
            secrets.extend_from_slice(&commands.secrets);
            ran.hide(&secrets);
            return Ok(no_talk(ran, &commands));
        }
        let remote = plan.remote;
        let (Some((branch, from)), Some(theirs)) = (plan.head, plan.branch) else {
            // (it may follow none)
            let behind = match count(reader, repo, &["HEAD..@{upstream}"], stop) {
                Err(Trouble::Failed(_)) => None,
                behind => Some(behind?),
            };
            return Ok(End::Fetched(Box::new(Fetched {
                remote,
                behind,
                next: None,
            })));
        };
        let ask = ["rev-parse", "--verify", "-q", "FETCH_HEAD^{commit}"];
        let done = reader.ok(&git::ask_args(&repo.top, &ask), PLAIN, stop)?;
        let Some(to) = Oid::parse(done.out.trim_ascii_end()) else {
            return Err(Trouble::Failed("FETCH_HEAD".into()));
        };
        let beyond = |a: &Oid, b: &Oid| {
            let words = [a.as_str(), &format!("^{}", b.as_str())];
            count(reader, repo, &words, stop)
        };
        let (new, own) = (beyond(&to, &from)?, beyond(&from, &to)?);
        if new > 0 && own > 0 {
            return Ok(End::Refused(crate::tr!(
                "받았지만 합치지 않음: 여기에만 있는 커밋 {own}개, 원격에만 있는 커밋 {new}개로 갈라짐. 터미널에서 merge나 rebase로 합치세요",
                "Fetched, but not merged: {own} commits are only here and {new} only there. Merge or rebase in a terminal"
            )));
        }
        let short = theirs.strip_prefix("refs/heads/").unwrap_or(&theirs);
        let next = (new > 0).then(|| Merge {
            branch,
            from,
            to,
            name: format!("{remote}/{short}"),
            count: new,
        });
        Ok(End::Fetched(Box::new(Fetched {
            behind: Some(new),
            next,
            remote,
        })))
    }

    /// The second half of a pull. It never makes a commit.
    pub(crate) fn try_merge(
        &self,
        reader: &Reader,
        repo: &Repo,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        let Some(merge) = &order.merge else {
            return Ok(End::Refused("?".into()));
        };
        let at = |stop: Stop| git_switch::at(reader, repo, &merge.branch, stop);
        let there = git_switch::head(reader, repo).as_ref() == Some(&merge.branch);
        if repo.doing().is_some() || !there || at(stop)?.as_ref() != Some(&merge.from) {
            let why = t(
                "받았지만 합치지 않음: 그 사이 브랜치가 바뀜. 다시 pull하세요",
                "Fetched, but not merged: the branch changed meanwhile. Pull again",
            );
            return Ok(End::Refused(why.into()));
        }
        // (it reads the files whose time changed)
        let away = reader.not_here(repo, stop)?;
        if away > order.downloads {
            return Ok(End::AskDownload(away));
        }
        let (consent, commands) = git_switch::judge(reader, repo, Some(&merge.to), None, stop)?;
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
        let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
        // (each of these can be set otherwise; an autostash may end in a
        // conflict, and an ignored file may be the only copy)
        let options = [
            "merge",
            "-q",
            "--ff-only",
            "--no-squash",
            "--no-autostash",
            "--no-overwrite-ignore",
        ];
        args.extend(options.map(OsString::from));
        args.push(merge.to.as_str().into());
        let ran = self.run_with(&args, &ENGLISH, progress)?;
        // the hook after it runs when it is done, and git ends well also when
        // it could not write a file
        let done = ran.code == Some(0) && !ran.stopped;
        let clean = done && !ran.tells(commands.only_git);
        let there = at(&|| false).is_ok_and(|now| now.as_ref() == Some(&merge.to));
        let kept = ran.code == Some(1) && !ran.stopped;
        let ill = (!clean).then(|| not_done(&lock, ran, &commands));
        let ill = match ill {
            Some(mut end) if !there => {
                if let End::Failed { said, .. } = &mut end {
                    said.push(match kept {
                        true => t(
                            "바꾼 파일이나 git이 무시하는 파일을 덮어쓰게 되면 합치지 않습니다. 바꾼 파일은 먼저 커밋하거나 stash 목록(s)에서 a로 넣고 다시 pull하세요.",
                            "Nothing is merged that would overwrite changed or ignored files. Commit changed files first, or put them away with a in the stashes (s), then pull again.",
                        ),
                        false => t(
                            "파일은 이미 바뀌었을 수 있습니다. 변경 목록(g)을 보세요.",
                            "Files may have changed already: look at the changes (g).",
                        ),
                    }
                    .into());
                }
                return Ok(end);
            }
            ill => ill,
        };
        let branch = String::from_utf8_lossy(&merge.branch);
        let branch = branch.strip_prefix("refs/heads/").unwrap_or(&branch);
        Ok(End::Merged(Box::new(Merged {
            branch: branch.into(),
            name: merge.name.clone(),
            count: merge.count,
            gone: Vec::new(),
            ill,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::gitstat::testgit::{alone, git};
    use std::path::Path;
    use std::time::Duration;
    use tempfile::TempDir;

    fn set(key: &str, value: &str) -> Setting {
        Setting {
            scope: b"local".to_vec(),
            key: key.into(),
            value: Some(value.into()),
        }
    }

    fn wants(pull: bool) -> Fetch {
        Fetch {
            pull,
            ..Default::default()
        }
    }

    #[test]
    fn the_settings_say_where_from() {
        let from = |name: &str, branch: Option<&str>| {
            let (name, branch) = (name.into(), branch.map(String::from));
            Ok(Source::Remote { name, branch })
        };
        let mut all = vec![set("remote.one.url", "u")];
        assert_eq!(source(&all, Some("m"), &wants(false)), from("one", None));
        assert_eq!(source(&all, None, &wants(false)), from("one", None));
        assert!(source(&all, None, &wants(true)).is_err());
        assert!(source(&all, Some("m"), &wants(true)).is_err());
        all.push(set("remote.two.url", "u"));
        let both = vec!["one".to_string(), "two".to_string()];
        assert_eq!(
            source(&all, Some("m"), &wants(false)),
            Ok(Source::Ask(both))
        );
        all.push(set("branch.m.remote", "two"));
        assert_eq!(source(&all, Some("m"), &wants(false)), from("two", None));
        all.push(set("branch.m.merge", "refs/heads/x"));
        let want = from("two", Some("refs/heads/x"));
        assert_eq!(source(&all, Some("m"), &wants(true)), want);
        all.push(set("remote.two.fetch", "+refs/heads/*:refs/remotes/two/*"));
        all.push(set("remote.two.fetch", "^refs/heads/wip"));
        assert_eq!(source(&all, Some("m"), &wants(true)), want);
        all.push(set("remote.two.fetch", "+refs/heads/*:refs/heads/*"));
        assert!(source(&all, Some("m"), &wants(true)).is_err());
        assert!(source(&all, Some("m"), &wants(false)).is_err());
        let vcs = [set("remote.one.url", "u"), set("remote.one.vcs", "hg")];
        assert!(source(&vcs, None, &wants(false)).is_err());
    }

    #[test]
    fn what_a_fetch_would_write_is_known() {
        for spec in [
            "+refs/heads/*:refs/heads/*",
            "refs/heads/a:refs/heads/b",
            "+refs/*:refs/*",
            "main:main",
            "refs/tags/*:refs/tags/*",
            "a:refs/remote/x",
        ] {
            assert!(writes_elsewhere(spec), "{spec}");
        }
        for spec in [
            "+refs/heads/*:refs/remotes/o/*",
            "refs/heads/main",
            "refs/heads/main:",
            "^refs/heads/x",
        ] {
            assert!(!writes_elsewhere(spec), "{spec}");
        }
        for name in ["refs/heads/a", "refs/heads/a/한글"] {
            assert!(is_a_branch(name), "{name}");
        }
        for name in [
            "refs/heads/a:refs/heads/b",
            "refs/heads/*",
            "a",
            "refs/heads/",
            "refs/tags/a",
        ] {
            assert!(!is_a_branch(name), "{name}");
        }
    }

    // ---- with git: the remote is a bare repository in a temp folder ----

    /// A repository, the bare one it follows, and another that pushes there.
    fn three() -> Option<(TempDir, TempDir, TempDir)> {
        let tmp = repo()?;
        write(tmp.path(), "a", "1");
        commit_all(tmp.path(), "one");
        let (bare, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        git(bare.path(), &["init", "-q", "--bare", "-b", "main"]);
        let at = bare.path().to_str().unwrap().replace('\\', "/");
        git(tmp.path(), &["remote", "add", "r0", &at]);
        git(tmp.path(), &["push", "-q", "-u", "r0", "main"]);
        git(other.path(), &["clone", "-q", &at, "."]);
        Some((tmp, bare, other))
    }

    fn theirs(other: &TempDir, name: &str, text: &str) {
        write(other.path(), name, text);
        commit_all(other.path(), "theirs");
        git(other.path(), &["push", "-q", "origin", "main"]);
    }

    fn ask(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        let out = cmd.envs(alone()).arg("-C").arg(dir).args(args).output();
        String::from_utf8_lossy(&out.unwrap().stdout).trim().into()
    }

    fn text(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap_or_default()
    }

    fn carry(dir: &Path, order: &Order, yes: bool) -> End {
        let r = reader();
        Writer::alone(Duration::from_secs(60)).carry_out(
            &r,
            &|stop| r.open(dir, &|_| true, stop),
            order,
            &|_| yes,
            &Progress::default(),
        )
    }

    fn fetch(dir: &Path, pull: bool, place: Place) -> End {
        let fetch = Fetch {
            place,
            ..wants(pull)
        };
        carry(dir, &Order::fetch(fetch), true)
    }

    /// What a pull found, to go on to.
    fn next(dir: &Path) -> Merge {
        match fetch(dir, true, Place::NoTerminal) {
            End::Fetched(done) => done.next.expect("something new"),
            end => panic!("{end:?}"),
        }
    }

    #[test]
    fn a_fetch_changes_no_file_and_no_branch() {
        for place in [Place::NoTerminal, Place::Terminal] {
            let Some((tmp, _bare, other)) = three() else {
                return;
            };
            let d = tmp.path();
            theirs(&other, "a", "22");
            let was = ask(d, &["rev-parse", "HEAD"]);
            assert_eq!(fetch(d, false, Place::Worker), End::Sign);
            assert_eq!(ask(d, &["rev-parse", "r0/main"]), was);
            let End::Fetched(done) = fetch(d, false, place) else {
                panic!("not fetched");
            };
            assert_eq!((done.behind, done.next), (Some(1), None));
            assert_eq!(ask(d, &["rev-parse", "HEAD"]), was);
            assert_eq!(text(d, "a"), "1");
            assert_ne!(ask(d, &["rev-parse", "r0/main"]), was);
        }
    }

    #[test]
    fn the_tags_of_the_user_stay() {
        let Some((tmp, _bare, _other)) = three() else {
            return;
        };
        let d = tmp.path();
        git(d, &["tag", "mine"]);
        for key in ["fetch.prune", "fetch.pruneTags", "remote.r0.pruneTags"] {
            git(d, &["config", key, "true"]);
        }
        let end = fetch(d, false, Place::NoTerminal);
        assert!(matches!(end, End::Fetched(_)), "{end:?}");
        assert_eq!(ask(d, &["tag"]), "mine");
    }

    #[test]
    fn a_pull_goes_on_to_what_came() {
        let Some((tmp, _bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        let End::Fetched(done) = fetch(d, true, Place::Terminal) else {
            panic!("not fetched");
        };
        assert_eq!((done.behind, done.next), (Some(0), None));
        theirs(&other, "a", "22");
        theirs(&other, "b", "new");
        // (neither makes a commit, or only stages)
        git(d, &["config", "merge.ff", "false"]);
        git(d, &["config", "branch.main.mergeoptions", "--squash"]);
        let merge = next(d);
        assert_eq!((merge.count, &*merge.name), (2, "r0/main"));
        assert_eq!(text(d, "a"), "1");
        let End::Merged(done) = carry(d, &Order::merge(merge.clone()), true) else {
            panic!("not merged");
        };
        assert_eq!((&*done.branch, done.count, &done.ill), ("main", 2, &None));
        assert_eq!((text(d, "a"), text(d, "b")), ("22".into(), "new".into()));
        assert_eq!(ask(d, &["rev-parse", "HEAD"]), merge.to.as_str());
        assert_eq!(ask(d, &["status", "--short"]), "");
        // it was found for another commit: not again
        let end = carry(d, &Order::merge(merge), true);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
    }

    #[test]
    fn commits_on_both_sides_are_not_merged() {
        let Some((tmp, _bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        theirs(&other, "b", "theirs");
        write(d, "c", "ours");
        commit_all(d, "ours");
        let was = ask(d, &["rev-parse", "HEAD"]);
        let End::Refused(why) = fetch(d, true, Place::NoTerminal) else {
            panic!("not refused");
        };
        assert!(why.contains("갈라짐"), "{why}");
        assert_eq!(ask(d, &["rev-parse", "HEAD"]), was);
    }

    #[test]
    fn a_changed_or_ignored_file_is_not_written_over() {
        for ignored in [false, true] {
            let Some((tmp, _bare, other)) = three() else {
                return;
            };
            let d = tmp.path();
            let name = if ignored { "secret" } else { "a" };
            git(other.path(), &["config", "core.excludesFile", "none"]);
            theirs(&other, name, "theirs");
            write(d, ".git/info/exclude", "secret\n");
            write(d, name, "mine, longer");
            git(d, &["config", "merge.autostash", "true"]);
            let merge = next(d);
            let end = carry(d, &Order::merge(merge.clone()), true);
            assert!(matches!(end, End::Failed { .. }), "{ignored}: {end:?}");
            assert_eq!(text(d, name), "mine, longer");
            assert_eq!(ask(d, &["rev-parse", "HEAD"]), merge.from.as_str());
            assert_eq!(ask(d, &["stash", "list"]), "");
        }
    }

    #[test]
    fn a_program_of_the_repository_is_asked_about_first() {
        let Some((tmp, _bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        theirs(&other, "a", "22");
        let merge = next(d);
        let ran = d.join(".git/ran");
        let up = "echo x > .git/ran; git-upload-pack";
        git(d, &["config", "remote.r0.uploadpack", up]);
        let was = ask(d, &["rev-parse", "HEAD"]);
        for place in [Place::Worker, Place::NoTerminal, Place::Terminal] {
            for pull in [false, true] {
                let fetch = Fetch {
                    place,
                    ..wants(pull)
                };
                let end = carry(d, &Order::fetch(fetch), false);
                assert!(matches!(end, End::AskRun(_)), "{end:?}");
            }
        }
        let end = carry(d, &Order::merge(merge), false);
        assert!(matches!(end, End::AskRun(_)), "{end:?}");
        assert!(!ran.exists());
        assert_eq!(ask(d, &["rev-parse", "HEAD"]), was);
        // the same with a yes: it is a bait
        let end = fetch(d, false, Place::NoTerminal);
        assert!(matches!(end, End::Fetched(_)), "{end:?}");
        assert!(ran.exists());
    }

    /// Hooks in the work tree come with what is merged: asked each time.
    #[test]
    fn hooks_that_come_with_the_files_are_asked_about() {
        let Some((tmp, _bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        theirs(&other, "hk/post-merge", "#!/bin/sh\n");
        git(d, &["config", "core.hooksPath", "hk"]);
        let end = carry(d, &Order::merge(next(d)), true);
        let End::AskRun(consent) = end else {
            panic!("{end:?}");
        };
        let with = consent.with.expect("those of the commit");
        assert_eq!(with.hooks, Some(vec!["post-merge".to_string()]));
    }

    #[test]
    fn what_starts_a_program_or_writes_elsewhere_is_refused() {
        let Some((tmp, _bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        theirs(&other, "a", "22");
        git(d, &["branch", "mine"]);
        for (key, value) in [
            ("remote.r0.url", "foo::x"),
            ("remote.r0.url", "HTTPS://h/x"),
            ("remote.r0.fetch", "+refs/heads/*:refs/heads/*"),
            ("branch.main.merge", "refs/heads/main:refs/heads/mine"),
        ] {
            let was = ask(d, &["config", key]);
            let mine = ask(d, &["rev-parse", "mine"]);
            git(d, &["config", key, value]);
            let end = fetch(d, true, Place::NoTerminal);
            assert!(matches!(end, End::Refused(_)), "{value}: {end:?}");
            assert_eq!(ask(d, &["rev-parse", "mine"]), mine);
            git(d, &["config", key, &was]);
        }
    }
}
