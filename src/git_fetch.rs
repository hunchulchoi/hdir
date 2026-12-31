//! Fetching for the Git pane, and going on to what came (HDIR-329,
//! `docs/git.md` §6). `git pull` is not used: it runs what the name of a
//! remote says. A pull is two orders here: the fetch has the terminal, and
//! the merge writes files as a switch does.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::git::{self, Oid};
use crate::git_commit::{Place, doing_name};
use crate::git_do::{Allowed, End, Order, Progress, Verb, Writer, locked, not_done};
use crate::git_push::{self, last, no_talk};
use crate::git_run::{PLAIN, Reader, Repo, Stop, Trouble};
use crate::git_switch::{self, ENGLISH};
use crate::git_trust::Seal;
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

/// Do the settings of the branch or of the user name a strategy? `--ff-only`
/// says nothing then: `ours` makes a commit without what came.
fn names_a_strategy(settings: &[Setting], branch: &str) -> bool {
    let fine = [
        "--ff",
        "--no-ff",
        "--ff-only",
        "--squash",
        "--no-squash",
        "--commit",
        "--no-commit",
        "--edit",
        "--no-edit",
        "--stat",
        "--no-stat",
        "-n",
        "--log",
        "--no-log",
        "--signoff",
        "--autostash",
        "--no-autostash",
        "-v",
        "-q",
    ];
    let options = last(settings, &format!("branch.{branch}.mergeoptions")).unwrap_or_default();
    let twohead = last(settings, "pull.twohead").unwrap_or_default();
    let usual = |name: &str| matches!(name, "ort" | "recursive");
    !options.split_whitespace().all(|word| fine.contains(&word))
        || !twohead.split_whitespace().all(usual)
}

/// Before Windows connects to another computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Share {
    /// Empty for an address that is no remote's yet.
    pub remote: String,
    /// The computer.
    pub host: String,
    /// The address, to show.
    pub shown: String,
    pub seal: Seal,
}

impl Share {
    /// For a new repository in `into`; `None`: it is no shared folder.
    pub(crate) fn of(address: &str, into: &Path) -> Option<Share> {
        let host = on_a_server(address, into)?;
        Some(Share {
            remote: String::new(),
            shown: git_push::without_login(address).unwrap_or_else(|| host.clone()),
            host,
            seal: Seal::of_address(address),
        })
    }
}

/// `%2F` is `/` in the address of a `file://`.
fn decoded(text: &str) -> String {
    let (bytes, mut out, mut at) = (text.as_bytes(), Vec::new(), 0);
    while let Some(&b) = bytes.get(at) {
        let hex = bytes.get(at + 1..at + 3).filter(|_| b == b'%');
        let hex = hex.filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        let hex = hex.and_then(|h| std::str::from_utf8(h).ok());
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) => {
                out.push(b);
                at += 3;
            }
            None => {
                out.push(b);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The computer in `//computer/share` and the like, as Windows reads that.
/// In doubt it is one: that only asks.
fn computer(address: &str) -> Option<String> {
    let path = match address.strip_prefix("file://").map(decoded) {
        None => address.to_string(),
        Some(rest) if rest.starts_with('/') || rest.as_bytes().get(1) == Some(&b':') => rest,
        // (git puts these in front of all else, a `\` too)
        Some(rest) => format!("//{rest}"),
    };
    let path = path.replace('\\', "/");
    let device = path.strip_prefix("/??/");
    let mut parts = device
        .or_else(|| path.strip_prefix("//"))?
        .split('/')
        .filter(|part| !part.is_empty());
    let mut first = parts.next()?;
    if device.is_none() {
        // `//?/C:/x` and `//./C:/x` are names of devices, others are servers
        if !matches!(first, "?" | ".") {
            return Some(first.into());
        }
        first = parts.next()?;
    }
    if first.eq_ignore_ascii_case("UNC") {
        return parts.next().map(String::from);
    }
    // (`C:/../UNC/server` leads out of the drive)
    let drive = first.len() == 2 && first.ends_with(':');
    (!drive || parts.any(|part| part == "..")).then(|| first.to_string())
}

/// The computer Windows would connect to for a fetch from `address`, and
/// not the one `top` is on. Only that tells it who the user is.
fn on_a_server(address: &str, top: &Path) -> Option<String> {
    // (these are in this one)
    let here = ["localhost", "wsl.localhost", "wsl$"];
    let host = computer(address).filter(|_| cfg!(windows))?;
    if here.iter().any(|name| name.eq_ignore_ascii_case(&host)) {
        return None;
    }
    let own = computer(&top.to_string_lossy());
    (!own.is_some_and(|own| own.eq_ignore_ascii_case(&host))).then_some(host)
}

/// `address` as git writes it in `FETCH_HEAD` (measured with 2.43 and 2.54):
/// without a login, the `/` at its end and `.git`.
fn as_written(address: &str) -> String {
    let (scheme, rest) = match address.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), address),
    };
    // (the login ends at the first `@`; a folder has none)
    let host = rest.find('/').unwrap_or(rest.len());
    let login = rest.find('@').filter(|at| *at < host);
    let login = login.filter(|at| !scheme.is_empty() || rest[*at..host].contains(':'));
    let bare = rest[login.map_or(0, |at| at + 1)..].trim_end_matches('/');
    format!("{scheme}{}", bare.strip_suffix(".git").unwrap_or(bare))
}

/// What was fetched last, when that is `branch` of `address` alone: another
/// git may have fetched since.
fn fetched_last(file: &str, branch: &str, address: &str) -> Option<Oid> {
    let short = branch.strip_prefix("refs/heads/")?;
    // (with `tagOpt=--tags` all the tags are there too, with this mark)
    let mut lines = file.lines().filter(|l| !l.contains("\tnot-for-merge\t"));
    let (line, None) = (lines.next()?, lines.next()) else {
        return None;
    };
    let mut parts = line.splitn(3, '\t');
    let (oid, mark, from) = (parts.next()?, parts.next()?, parts.next()?);
    let it = mark.is_empty() && from == format!("branch '{short}' of {}", as_written(address));
    Oid::parse(oid.as_bytes()).filter(|_| it)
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
        if names_a_strategy(settings, branch) {
            return Err(crate::tr!(
                "합치는 방법을 정한 설정(branch.{branch}.mergeoptions나 pull.twohead)이 있어 여기서 pull하지 않습니다. 터미널에서 하세요",
                "The settings say how to merge (branch.{branch}.mergeoptions or pull.twohead), so there is no pull here. Use a terminal"
            ));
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
    if git_push::is_another(settings, &name) {
        return Err(git_push::another(&name));
    }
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
    /// The branch follows one of this remote.
    follows: bool,
    /// It is a shared folder of another computer.
    share: Option<Share>,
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
    let share = match (
        on_a_server(first, &repo.top),
        git_push::without_login(first),
    ) {
        (None, _) => None,
        (Some(_), None) => return hidden(),
        (Some(host), Some(shown)) => Some(Share {
            remote: remote.clone(),
            host,
            shown,
            seal: Seal::of_address(first),
        }),
    };
    let of_branch = short.and_then(|b| last(&settings, &format!("branch.{b}.remote")));
    let follows = of_branch.as_ref() == Some(&remote);
    Ok(Ok(Plan {
        follows,
        share,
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
        if let Some(share) = &plan.share
            && !allowed(&share.seal)
        {
            return Ok(End::AskShare(Box::new(share.clone())));
        }
        let (consent, commands) = git_write::judge(reader, repo, stop)?;
        if let Some(consent) = consent
            && !allowed(&consent.seal)
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
        // (`fetch.pruneTags` takes away the tags that only the user has)
        let options = ["fetch", "--no-recurse-submodules", "--no-prune-tags"];
        args.extend(options.map(OsString::from));
        // (`tagOpt` may say to take all the tags along)
        args.extend(plan.branch.iter().map(|_| "--no-tags".into()));
        args.push("--".into());
        args.push((&plan.remote).into());
        args.extend(plan.branch.iter().map(OsString::from));
        let mut ran = match fetch.place {
            Place::Worker => return Ok(End::Sign),
            Place::Terminal => self.in_terminal(&args, progress, false)?,
            Place::NoTerminal => self.talk_alone(&args, progress)?,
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
                behind => plan.follows.then_some(behind?),
            };
            return Ok(End::Fetched(Box::new(Fetched {
                remote,
                behind,
                next: None,
            })));
        };
        let file = std::fs::read(repo.own.join("FETCH_HEAD")).unwrap_or_default();
        let file = String::from_utf8_lossy(&file);
        let first = plan.addresses.first().map_or("", |address| address);
        let Some(to) = fetched_last(&file, &theirs, first) else {
            let why = t(
                "받았지만 합치지 않음: FETCH_HEAD가 이 브랜치의 것이 아님. 다시 pull하세요",
                "Fetched, but not merged: FETCH_HEAD is not of this branch. Pull again",
            );
            return Ok(End::Refused(why.into()));
        };
        let beyond = |a: &Oid, b: &Oid| {
            let words = [a.as_str(), &format!("^{}", b.as_str())];
            count(reader, repo, &words, stop)
        };
        let (new, own) = (beyond(&to, &from)?, beyond(&from, &to)?);
        if new > 0 && own > 0 {
            return Ok(End::Refused(crate::tr!(
                "받음, 합치지 않음: 갈라짐(여기만 {own}, 원격만 {new}). 터미널에서 merge나 rebase",
                "Fetched, not merged: diverged ({own} here, {new} there). Merge or rebase in a terminal"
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
        // (they may have changed since the fetch)
        let set = reader.ok(&gitstat::settings_args(&repo.top), PLAIN, stop)?;
        let short = String::from_utf8_lossy(&merge.branch);
        let short = short.strip_prefix("refs/heads/").unwrap_or(&short);
        if set.truncated || names_a_strategy(&gitstat::settings(&set.out), short) {
            let why = t(
                "받았지만 합치지 않음: 합치는 방법을 정한 설정이 있음. 터미널에서 합치세요",
                "Fetched, but not merged: the settings say how to merge. Merge in a terminal",
            );
            return Ok(End::Refused(why.into()));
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
        // (it is 1 also when a file could not be written half way)
        let kept =
            ran.code == Some(1) && !ran.stopped && ran.text().contains("would be overwritten");
        let ill = (!clean).then(|| not_done(&lock, ran, &commands));
        let ill = match ill {
            // (a setting that is not known here, or a hook that went on)
            None if !there => {
                return Ok(End::Failed {
                    why: t(
                        "git은 끝났지만 브랜치가 받은 커밋에 있지 않음: 기록(h)을 보세요",
                        "git ended well, but the branch is not at the commit that came: look at the history (h)",
                    )
                    .into(),
                    said: Vec::new(),
                    record: "not at the commit".into(),
                });
            }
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
    fn a_remote_that_git_takes_for_another_is_refused() {
        let one = |key: &str, value: &str| vec![set("remote.one.url", "u"), set(key, value)];
        for all in [
            one("remote.one.url", ""),
            one("remotes.one", "evil e2"),
            one("remotes.ONE", "evil"),
        ] {
            assert!(source(&all, None, &wants(false)).is_err(), "{all:?}");
        }
        assert!(source(&one("remotes.two", "x"), None, &wants(false)).is_ok());
    }

    #[test]
    fn no_pull_where_a_strategy_is_set() {
        let with = |key: &str, value: &str| names_a_strategy(&[set(key, value)], "main");
        for value in [
            "-s ours",
            "--strategy=ours",
            "--no-ff -sours",
            "\"-s\" ours",
        ] {
            assert!(with("branch.main.mergeoptions", value), "{value}");
        }
        for value in ["", "--no-ff", "--squash  --log"] {
            assert!(!with("branch.main.mergeoptions", value), "{value}");
        }
        assert!(with("pull.twohead", "ours"));
        assert!(!with("pull.twohead", "ort"));
    }

    #[test]
    fn only_the_branch_that_was_fetched_is_taken() {
        let oid = "1".repeat(40);
        let line = |mark: &str, name: &str| format!("{oid}\t{mark}\tbranch '{name}' of h:x\n");
        let from =
            |file: &str, address: &str| fetched_last(file, "refs/heads/a/b", address).is_some();
        let read = |file: &str| from(file, "git@h:x.git");
        assert!(read(&line("", "a/b")));
        assert!(!read(&line("", "a")));
        assert!(!read(&line("not-for-merge", "a/b")));
        assert!(!read(&(line("", "a/b") + &line("", "c"))));
        assert!(read(&(line("not-for-merge", "x") + &line("", "a/b"))));
        assert!(!read(""));
        // the same name at another remote
        assert!(!from(&line("", "a/b"), "git@other:x.git"));
    }

    /// As both gits wrote it for each of these.
    #[test]
    fn an_address_is_known_as_git_writes_it() {
        for (address, want) in [
            ("../up.git", "../up"),
            ("../up.git//", "../up"),
            ("ssh://git@h/x/y.git", "ssh://h/x/y"),
            ("ssh://me:pw@h:22/x/y", "ssh://h:22/x/y"),
            ("ssh://h/x@y/z.git/", "ssh://h/x@y/z"),
            ("git@h:x/y.git", "h:x/y"),
            ("h:x/y.git", "h:x/y"),
            ("git@h:x/y@z.git", "h:x/y@z"),
            ("ssh://a@b@h/x", "ssh://b@h/x"),
            ("me@h:/x/.git", "h:/x/"),
        ] {
            assert_eq!(as_written(address), want, "{address}");
        }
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

    #[test]
    fn the_computer_of_a_shared_folder_is_known() {
        for (address, want) in [
            ("//srv/share/x", "srv"),
            ("///srv/share/x", "srv"),
            ("/\\srv/share/x", "srv"),
            ("//?/UNC/srv/share", "srv"),
            ("file://srv/share/x", "srv"),
            ("file:////srv/share/x", "srv"),
            ("file:///%2Fsrv/share/x", "srv"),
            ("file:///%5Csrv/share/x", "srv"),
            ("file://\\srv\\share/x", "srv"),
            ("file://%5Csrv/share/x", "srv"),
            ("//?/Unc/srv/share", "srv"),
            ("/??/UNC/srv/share", "srv"),
            ("//UNC/nas/x", "UNC"),
            ("//./C:/../UNC/srv/share", "C:"),
            ("file://./C:/../UNC/srv/share", "C:"),
        ] {
            assert_eq!(computer(address).as_deref(), Some(want), "{address}");
        }
        for address in [
            "C:/y",
            "../y",
            "/y",
            "//?/C:/y",
            "//./C:/y",
            "file:///C:/y",
            "file:///C:/my%20y",
            "file://C:/y",
            "https://h/x",
            "git@h:x",
        ] {
            assert_eq!(computer(address), None, "{address}");
        }
        let (there, here) = (Path::new("//SRV/a"), Path::new("C:/a"));
        assert_eq!(on_a_server("//srv/b", there), None);
        assert_eq!(on_a_server("//wsl.localhost/Ubuntu/x", here), None);
        let want = cfg!(windows).then(|| "srv".to_string());
        assert_eq!(on_a_server("//srv/b", here), want);
        // also where it is not clear what in the address is a login
        let share = Share::of("//srv/a://b@c", here);
        assert_eq!(share.map(|share| share.host), want);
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

    /// An old file in `.git/remotes` counts where the address is empty.
    #[test]
    fn an_old_file_or_a_group_does_not_write_over_a_branch() {
        let Some((tmp, bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        git(d, &["branch", "mine"]);
        theirs(&other, "a", "22");
        let mine = ask(d, &["rev-parse", "mine"]);
        let at = bare.path().to_str().unwrap().replace('\\', "/");
        let spec = "+refs/heads/main:refs/heads/mine";
        write(d, ".git/remotes/r0", &format!("URL: {at}\nPull: {spec}\n"));
        git(d, &["config", "remote.r0.url", ""]);
        for name in ["e1", "e2"] {
            git(d, &["config", &format!("remote.{name}.url"), &at]);
            git(d, &["config", &format!("remote.{name}.fetch"), spec]);
        }
        for pull in [false, true] {
            let end = fetch(d, pull, Place::NoTerminal);
            assert!(matches!(end, End::Refused(_)), "{end:?}");
        }
        git(d, &["config", "remote.r0.url", &at]);
        git(d, &["config", "remotes.r0", "e1 e2"]);
        let end = fetch(d, false, Place::NoTerminal);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert_eq!(ask(d, &["rev-parse", "mine"]), mine);
    }

    /// The settings changed between the two halves of the pull.
    #[test]
    fn a_strategy_set_after_the_fetch_stops_the_merge() {
        let Some((tmp, _bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        theirs(&other, "a", "22");
        let merge = next(d);
        let from = merge.from.clone();
        git(d, &["config", "branch.main.mergeoptions", "-s ours"]);
        // (without a name git would fail before the commit)
        git(d, &["config", "user.name", "t"]);
        git(d, &["config", "user.email", "t@t"]);
        let end = carry(d, &Order::merge(merge), true);
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert_eq!(ask(d, &["rev-parse", "HEAD"]), from.as_str());
    }

    #[test]
    fn a_pull_works_where_all_tags_are_fetched() {
        let Some((tmp, _bare, other)) = three() else {
            return;
        };
        let d = tmp.path();
        theirs(&other, "a", "22");
        git(other.path(), &["tag", "v1"]);
        git(other.path(), &["push", "-q", "origin", "v1"]);
        git(d, &["config", "remote.r0.tagOpt", "--tags"]);
        assert_eq!(next(d).count, 1);
        assert_eq!(ask(d, &["tag"]), "");
    }

    /// Asked about before anything connects there.
    #[cfg(windows)]
    #[test]
    fn a_shared_folder_of_another_computer_is_asked_about() {
        let Some((tmp, _bare, _other)) = three() else {
            return;
        };
        let d = tmp.path();
        let address = "//srv.invalid/share/x";
        git(d, &["config", "remote.r0.url", address]);
        for place in [Place::Worker, Place::NoTerminal, Place::Terminal] {
            for pull in [false, true] {
                let fetch = Fetch {
                    place,
                    ..wants(pull)
                };
                let End::AskShare(share) = carry(d, &Order::fetch(fetch), false) else {
                    panic!("not asked");
                };
                assert_eq!((&*share.host, &*share.shown), ("srv.invalid", address));
            }
        }
        // (only what is to come next: it does not connect)
        assert_eq!(fetch(d, false, Place::Worker), End::Sign);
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
