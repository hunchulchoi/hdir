//! Pushing a branch for the Git pane (HDIR-329, `docs/git.md` §6): first where
//! it would go and what, to be asked about.

use std::ffi::OsString;

use crate::git::{self, Commit, Oid};
use crate::git_commit::Place;
use crate::git_do::{Allowed, End, Order, Progress, Ran, Verb, Writer, failed};
use crate::git_run::{PLAIN, Reader, Repo, Stop, Trouble};
use crate::git_switch::ENGLISH;
use crate::git_write::{self, Commands};
use crate::gitstat::{self, RunError, Setting};
use crate::i18n::t;

/// So many commits are named in the question.
pub const NAMED: usize = 8;

/// What the user asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Push {
    /// The remote that was picked, where the settings name none.
    pub remote: Option<String>,
    /// What the user said yes to.
    pub plan: Option<Plan>,
    pub place: Place,
}

/// What would be pushed, and where to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Without `refs/heads/`; it has the same name there.
    pub branch: String,
    /// This commit goes, also when the branch has gone on since.
    pub oid: Oid,
    pub remote: String,
    /// All that git pushes to, after `pushurl`, `insteadOf` and the like.
    /// With the logins: see [`without_login`].
    pub addresses: Vec<(String, Kind)>,
    /// They are not where git fetches from.
    pub elsewhere: bool,
    /// Where git last saw the branch there. `None`: not at all.
    pub old: Option<Oid>,
    /// So many commits are not there, the last [`NAMED`] of them first.
    pub count: usize,
    pub commits: Vec<Commit>,
    /// The branch follows none yet: note this one.
    pub follow: bool,
}

/// What came of it.
#[derive(Debug, PartialEq, Eq)]
pub struct Pushed {
    pub branch: String,
    pub remote: String,
    pub count: usize,
    /// So many of so many addresses have it now.
    pub done: usize,
    pub of: usize,
    /// Something went: not all of them had it before.
    pub sent: bool,
    /// What git said of the others.
    pub refused: Vec<String>,
    /// The branch follows the one there now, or could not be made to.
    pub follows: Option<bool>,
    pub ill: Option<End>,
}

impl Order {
    pub fn push(push: Push) -> Order {
        Order {
            push: Some(push),
            ..Order::of(Verb::Push)
        }
    }
}

/// Where a branch goes by the settings.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// `follow`: see [`Plan::follow`].
    Remote {
        name: String,
        follow: bool,
    },
    Ask(Vec<String>),
}

/// The value of `key` that counts.
pub(crate) fn last(settings: &[Setting], key: &str) -> Option<String> {
    let mut all = settings.iter().rev();
    let set = all.find(|s| s.key == key.as_bytes())?;
    Some(String::from_utf8_lossy(set.value.as_deref().unwrap_or_default()).into_owned())
}

/// The remotes that have an address, and a name to use in a command.
pub(crate) fn names(settings: &[Setting]) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for set in settings {
        let name = set.key.strip_prefix(b"remote.");
        let name = name.and_then(|rest| rest.strip_suffix(b".url"));
        // (git would take such a name for an option, or a part of one for a
        // pattern)
        let fine = |name: &&str| {
            !name.starts_with('-')
                && !name.contains(|c: char| c.is_control() || "*?[\\ ".contains(c))
        };
        let name = name.and_then(|name| std::str::from_utf8(name).ok());
        if let Some(name) = name.filter(fine)
            && !names.iter().any(|n| n == name)
        {
            names.push(name.into());
        }
    }
    names
}

/// Would git take `name` for something else than the remote of the settings?
/// Then nothing that is looked at here is what it uses.
pub(crate) fn is_another(settings: &[Setting], name: &str) -> bool {
    let (url, group) = (format!("remote.{name}.url"), format!("remotes.{name}"));
    settings.iter().any(|s| {
        // an empty one takes all of them back in git from 2.46 on: then the
        // old files in `.git/remotes` count, with refspecs of their own
        let none = s.key == url.as_bytes() && s.value.as_ref().is_none_or(Vec::is_empty);
        // (a group: `fetch` goes to each of its members)
        none || s.key.eq_ignore_ascii_case(group.as_bytes())
    })
}

pub(crate) fn another(name: &str) -> String {
    crate::tr!(
        "설정에 원격 {name}의 빈 주소나 같은 이름의 원격 묶음(remotes.{name})이 있어 여기서 쓰지 않습니다. 터미널에서 하세요",
        "The settings have an empty address for the remote {name}, or a group of that name (remotes.{name}), so it is not used here. Use a terminal"
    )
}

/// `branch` without `refs/heads/`. `Err`: why it is not pushed.
fn target(settings: &[Setting], branch: &str, picked: Option<&str>) -> Result<Target, String> {
    let last = |key: String| last(settings, &key);
    let mut names = names(settings);
    let of_branch = last(format!("branch.{branch}.remote"));
    let set = last(format!("branch.{branch}.pushremote"))
        .or_else(|| last("remote.pushdefault".into()))
        .or_else(|| of_branch.clone().filter(|name| name != "."));
    let name = match picked.map(str::to_string).or(set) {
        // (it may be an address too, or a name that is gone)
        Some(name) if !names.contains(&name) => {
            return Err(t(
                "이 브랜치의 설정이 가리키는 원격을 쓸 수 없어 push하지 않습니다. 터미널에서 하세요",
                "The settings of this branch lead to no remote that can be used, so there is no push here. Use a terminal",
            )
            .into());
        }
        Some(name) => name,
        // (each is a button)
        None if names.len() > 6 => {
            return Err(t(
                "원격이 너무 많음: git config remote.pushDefault로 하나를 정하세요",
                "Too many remotes: name one with git config remote.pushDefault",
            )
            .into());
        }
        None if names.len() > 1 => return Ok(Target::Ask(names)),
        None => names.pop().ok_or_else(|| {
            t(
                "원격이 없음 (git remote add)",
                "There is no remote (git remote add)",
            )
            .to_string()
        })?,
    };
    if is_another(settings, &name) {
        return Err(another(&name));
    }
    if last(format!("remote.{name}.vcs")).is_some() {
        return Err(crate::tr!(
            "원격 {name}은(는) 다른 프로그램으로 보내는 것이라 여기서 push하지 않습니다. 터미널에서 하세요",
            "Another program sends to the remote {name}, so there is no push to it here. Use a terminal"
        ));
    }
    // git itself refuses this too, unless told otherwise (push.default)
    let merge = last(format!("branch.{branch}.merge"));
    let there = merge.as_ref().filter(|_| of_branch.as_ref() == Some(&name));
    if let Some(there) = there
        && there.strip_prefix("refs/heads/") != Some(branch)
    {
        return Err(crate::tr!(
            "이 브랜치는 이름이 다른 {there}을(를) 따라가서 여기서 push하지 않습니다. 터미널에서 하세요",
            "This branch follows one of another name, {there}, so there is no push here. Use a terminal"
        ));
    }
    // (what the user set of it stays, be it half)
    let follow = merge.is_none() && of_branch.as_ref().is_none_or(|set| *set == name);
    Ok(Target::Remote { name, follow })
}

/// `Err`: what to say or to ask first.
fn plan(
    reader: &Reader,
    repo: &Repo,
    push: &Push,
    stop: Stop,
) -> Result<Result<Plan, End>, Trouble> {
    let refused = |why: String| Ok(Err(End::Refused(why)));
    let ask = |words: &[&str]| reader.ok(&git::ask_args(&repo.top, words), PLAIN, stop);
    let on = match ask(&["symbolic-ref", "-q", "HEAD"]) {
        Err(Trouble::Failed(_)) => Vec::new(),
        done => done?.out,
    };
    let branch = on.trim_ascii_end().strip_prefix(b"refs/heads/");
    let Some(branch) = branch else {
        return refused(
            t(
                "브랜치에 있지 않아 push하지 않음",
                "Not pushed: HEAD is on no branch",
            )
            .into(),
        );
    };
    let branch = match std::str::from_utf8(branch) {
        Ok(branch) if !branch.starts_with('-') => branch.to_string(),
        _ => {
            return refused(
                t(
                    "이 브랜치의 이름으로는 여기서 push하지 않습니다. 터미널에서 하세요",
                    "A branch with such a name is not pushed here. Use a terminal",
                )
                .into(),
            );
        }
    };
    let whole = format!("refs/heads/{branch}");
    let tip = match ask(&["rev-parse", "--verify", "-q", &whole]) {
        Err(Trouble::Failed(_)) => None,
        done => Oid::parse(done?.out.trim_ascii_end()),
    };
    let Some(oid) = tip else {
        return refused(t("아직 커밋이 없음", "There is no commit yet").into());
    };
    let done = reader.ok(&gitstat::settings_args(&repo.top), PLAIN, stop)?;
    if done.truncated {
        return refused(t("git 설정이 너무 많음", "Too many git settings").into());
    }
    let settings = gitstat::settings(&done.out);
    let (remote, follow) = match target(&settings, &branch, push.remote.as_deref()) {
        Ok(Target::Remote { name, follow }) => (name, follow),
        Ok(Target::Ask(names)) => return Ok(Err(End::AskRemote(names))),
        Err(why) => return refused(why),
    };
    let hidden = || {
        let why = t(
            "원격의 주소를 그대로 보여 줄 수 없어 push하지 않습니다. 터미널에서 하세요",
            "The address of the remote cannot be shown as it is, so there is no push here. Use a terminal",
        );
        refused(why.into())
    };
    // (one with a line end in it would be read as two)
    let its = format!("remote.{remote}.");
    let two = |v: &Vec<u8>| v.contains(&b'\n');
    if (settings.iter())
        .any(|s| s.key.starts_with(its.as_bytes()) && s.value.as_ref().is_some_and(two))
    {
        return hidden();
    }
    // (why it fails may have the address in it, as it is written)
    let done = match ask(&["remote", "get-url", "--push", "--all", "--", &remote]) {
        Err(Trouble::Failed(_)) => return hidden(),
        done => done?,
    };
    let fetched = match ask(&["remote", "get-url", "--all", "--", &remote]) {
        Err(Trouble::Failed(_)) => return hidden(),
        done => done?,
    };
    let elsewhere = done.out != fetched.out;
    let mut addresses = Vec::new();
    for line in done.out.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        // (where it goes has to be shown as it is)
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let text = std::str::from_utf8(line).ok();
        let whole =
            |text: &&str| text.len() <= 1000 && crate::compare_view::sanitize(text) == **text;
        let text = text.filter(whole);
        let Some(address) = text.filter(|text| without_login(text).is_some()) else {
            return hidden();
        };
        match kind(address) {
            Ok(kind) => addresses.push((address.to_string(), kind)),
            Err(why) => return refused(why),
        }
    }
    if addresses.is_empty() || done.truncated {
        return refused(t("원격의 주소가 없음", "The remote has no address").into());
    }
    let seen = format!("refs/remotes/{remote}/{branch}");
    let old = match ask(&["rev-parse", "--verify", "-q", &seen]) {
        Err(Trouble::Failed(_)) => None,
        done => Oid::parse(done?.out.trim_ascii_end()),
    };
    let beyond = match &old {
        Some(old) => vec![format!("^{}", old.as_str())],
        None => vec!["--not".into(), format!("--remotes={remote}")],
    };
    let count = |words: &[&str]| -> Result<usize, Trouble> {
        let mut all = vec!["rev-list", "--count"];
        all.extend(words);
        all.push("--");
        let done = ask(&all)?;
        let text = String::from_utf8_lossy(&done.out);
        let odd = |_| Trouble::Failed(format!("rev-list: {}", text.trim()));
        text.trim().parse().map_err(odd)
    };
    let mut words = vec![oid.as_str()];
    words.extend(beyond.iter().map(String::as_str));
    let new = count(&words)?;
    if let Some(old) = &old {
        let behind = count(&[old.as_str(), &format!("^{}", oid.as_str())])?;
        if behind > 0 {
            return refused(crate::tr!(
                "원격에 여기 없는 커밋이 {behind}개 있어 push하지 않음: 먼저 받아 합치세요",
                "Not pushed: the remote has {behind} commits that are not here. Fetch and merge them first"
            ));
        }
        if new == 0 {
            return refused(crate::tr!(
                "보낼 커밋이 없음 ({remote}/{branch}을(를) 마지막으로 본 때 기준)",
                "Nothing to push (by what was last seen of {remote}/{branch})"
            ));
        }
    }
    let done = reader.ok(
        &git::log_beyond_args(&repo.top, &oid, &beyond, NAMED),
        PLAIN,
        stop,
    )?;
    Ok(Ok(Plan {
        commits: git::parse_log(&done.out, done.truncated),
        count: new,
        branch,
        oid,
        remote,
        addresses,
        elsewhere,
        old,
        follow,
    }))
}

fn args(repo: &Repo, plan: &Plan) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
    // nothing else goes along, whatever the settings say
    let options = [
        "push",
        "--porcelain",
        "--no-follow-tags",
        "--recurse-submodules=no",
        "--",
    ];
    args.extend(options.map(OsString::from));
    args.push((&plan.remote).into());
    args.push(format!("{}:refs/heads/{}", plan.oid.as_str(), plan.branch).into());
    args
}

/// What git said of the branch at each address, in its order: it is there
/// now (`true`: it was not before), or why not.
fn answers(said: &str, plan: &Plan) -> Vec<Result<bool, String>> {
    let ours = format!("{}:refs/heads/{}", plan.oid.as_str(), plan.branch);
    let of_it = |line: &str| {
        let mut parts = line.splitn(3, '\t');
        let (flag, names, told) = (parts.next()?, parts.next()?, parts.next()?);
        (names == ours).then(|| match flag {
            " " | "*" => Ok(true),
            "=" => Ok(false),
            _ => Err(told.trim().to_string()),
        })
    };
    said.lines().filter_map(of_it).collect()
}

/// What may log in at the addresses, and what to show for it: git repeats an
/// address in what it says.
pub(crate) fn secrets<'a>(addresses: impl Iterator<Item = &'a String>) -> Vec<(String, String)> {
    addresses
        .filter_map(|address| {
            // (one that is not clear is refused before; hidden all the same)
            let hidden = || t("(값 숨김)", "(value hidden)").into();
            let shown = without_login(address).unwrap_or_else(hidden);
            (shown != *address).then(|| login_in(address, shown))
        })
        .flatten()
        .collect()
}

/// The shortest part that is hidden where it stands alone: a shorter one is
/// in too many words. (With what is around it in the address it always is.)
const ALONE: usize = 4;

/// What may log in at `address`, whole and in parts, and what to show for
/// each; for the address itself that is `shown`.
pub(crate) fn login_in(address: &str, shown: String) -> Vec<(String, String)> {
    let mut all = vec![(address.to_string(), shown)];
    let mut alone = |part: &str, least: usize| {
        if part.len() >= least {
            all.push((part.into(), "…".into()));
        }
    };
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    let query = rest.find(['?', '#']);
    // (a password may have an `@` in it, and what follows it too: each may
    // be where the login ends)
    let logins = || rest.match_indices('@').map(|(at, _)| &rest[..at]);
    for login in logins() {
        let (user, password) = login.split_once(':').unwrap_or((login, ""));
        alone(login, ALONE);
        // (a token may be there as the user; a short name is none)
        alone(user, 8);
        alone(password, ALONE);
    }
    if let Some(at) = query {
        alone(&rest[at + 1..], ALONE);
    }
    let whole = |login: &str| (format!("{login}@"), "…@".to_string());
    all.extend(logins().filter(|login| !login.is_empty()).map(whole));
    if let Some(at) = query.filter(|at| at + 1 < rest.len()) {
        all.push((rest[at..].into(), "?…".into()));
    }
    all
}

/// `text` with the second of each in the place of the first, longest first.
pub(crate) fn without(mut text: String, secrets: &[(String, String)]) -> String {
    let mut secrets: Vec<_> = secrets.iter().collect();
    secrets.sort_by_key(|(secret, _)| std::cmp::Reverse(secret.len()));
    for (secret, instead) in secrets {
        text = replaced(&text, secret, instead);
    }
    text
}

/// A short secret that is a word (`pass`) counts only where it stands alone,
/// not as a part of another one.
fn replaced(text: &str, secret: &str, instead: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    if secret.len() >= 8 || !secret.chars().all(word) {
        return text.replace(secret, instead);
    }
    let (mut out, mut from) = (String::new(), 0);
    for (at, _) in text.match_indices(secret) {
        let end = at + secret.len();
        let inside = text[..at].ends_with(word) || text[end..].starts_with(word);
        out += &text[from..at];
        out += if inside { secret } else { instead };
        from = end;
    }
    out + &text[from..]
}

/// How a git ended that talks to a remote and did not do it. The hooks of
/// the other side, a server and a helper for passwords write where git does:
/// none of it is kept in the record. (It uses no index: a lock of that says
/// nothing here.)
pub(crate) fn no_talk(ran: Ran, commands: &Commands) -> End {
    if ran.stopped {
        return End::Stopped { lock: None };
    }
    let code = crate::git_run::reason_in(b"", ran.code);
    match failed(ran, commands) {
        End::Failed { why, said, .. } => End::Failed {
            why,
            said,
            record: code,
        },
        end => end,
    }
}

/// A program for ssh to ask with that is not there. (Named whole, in a folder
/// that only an administrator writes to: one of the repository, or on the
/// PATH, must not be found by that name.)
const NOBODY: &str = "/System32/hdir-asks-nobody";

/// What makes the ssh of Windows end where it would ask. It waits for good
/// at a console that nobody sees, also with `GIT_TERMINAL_PROMPT=0`; the
/// others end by themselves (measured). `own`: the user has a program that
/// asks in a window, and it is that one's turn. ssh before 8.4 knows nothing
/// of this.
fn ask_nobody(windows: Option<&str>, own: bool) -> Vec<(&'static str, String)> {
    let Some(windows) = windows else {
        return Vec::new();
    };
    let mut envs = vec![("SSH_ASKPASS_REQUIRE", "force".to_string())];
    if !own {
        let folder = windows.replace('\\', "/");
        envs.push(("SSH_ASKPASS", folder + NOBODY));
    }
    envs
}

/// Did git or ssh end as it could not ask? They say so in English here. (Not
/// a server whose key changed or was revoked: that is a warning to read, not
/// a question.)
pub(crate) fn wants_an_answer(said: &str) -> bool {
    !said.contains("HOST IDENTIFICATION HAS CHANGED")
        && !said.contains("REVOKED HOST KEY")
        && [
            "could not read Username",
            "could not read Password",
            "terminal prompts disabled",
            // (a stored login that is no longer good)
            "Authentication failed for ",
            "Host key verification failed",
            // (with the ways to log in; a hook may be denied a file)
            "Permission denied (publickey",
            "Permission denied (password",
            "Permission denied (keyboard-interactive",
            "Permission denied (gssapi",
            "Permission denied (hostbased",
            "Permission denied, please try again",
        ]
        .iter()
        .any(|text| said.contains(text))
}

/// [`ask_nobody`] on this computer, and whether the user has a program of
/// their own.
pub(crate) fn nobody_here() -> (Vec<(&'static str, String)>, bool) {
    let windows =
        cfg!(windows).then(|| std::env::var("SystemRoot").unwrap_or_else(|_| "C:/Windows".into()));
    let own = std::env::var_os("SSH_ASKPASS").is_some_and(|program| !program.is_empty());
    (ask_nobody(windows.as_deref(), own), own)
}

/// `said` without the lines about [`NOBODY`], who is our doing. ssh says it
/// in two; the first alone is of another program that is not there.
pub(crate) fn without_nobody(said: &str) -> String {
    let ssh = |line: &str| line.starts_with("ssh_askpass: ");
    let mut lines = said.lines().peekable();
    let mut kept = Vec::new();
    while let Some(line) = lines.next() {
        let ours =
            line.starts_with("CreateProcessW failed") && lines.peek().is_some_and(|next| ssh(next));
        if !(ours || ssh(line) || line.contains(NOBODY)) {
            kept.push(line);
        }
    }
    kept.join("\n")
}

impl Writer {
    /// Run a git that talks to a remote where nobody can answer it here. No
    /// time limit: a window of the user's own helper may be open.
    pub(crate) fn talk_alone(
        &self,
        args: &[OsString],
        progress: &Progress,
    ) -> Result<Ran, RunError> {
        let (nobody, own) = nobody_here();
        let mut envs = vec![ENGLISH[0], ("GIT_TERMINAL_PROMPT", "0")];
        envs.extend(nobody.iter().map(|(name, value)| (*name, &**value)));
        let mut ran = self.run_with(args, &envs, progress)?;
        // (that it is not there is our doing)
        if !own && !nobody.is_empty() {
            ran.rewrite(without_nobody);
        }
        Ok(ran)
    }
}

/// A refusal in our own words, where it is known.
fn reason(told: &str) -> String {
    match told.contains("(fetch first)") || told.contains("(non-fast-forward)") {
        true => t(
            "원격에 여기 없는 커밋이 있음: 먼저 받아 합치세요",
            "the remote has commits that are not here: fetch and merge them first",
        )
        .into(),
        false => told.into(),
    }
}

impl Writer {
    pub(crate) fn try_push(
        &self,
        reader: &Reader,
        repo: &Repo,
        order: &Order,
        allowed: Allowed,
        progress: &Progress,
        stop: Stop,
    ) -> Result<End, Trouble> {
        let push = order.push.clone().unwrap_or_default();
        let plan = match plan(reader, repo, &push, stop)? {
            Ok(plan) => plan,
            Err(end) => return Ok(end),
        };
        match &push.plan {
            None => return Ok(End::AskPush(Box::new(plan))),
            Some(asked) if *asked != plan => {
                let why = t(
                    "묻는 사이 브랜치나 원격의 설정이 바뀌어 push하지 않음: m으로 다시 보세요",
                    "Not pushed: the branch or the settings of the remote changed since the question. Look again with m",
                );
                return Ok(End::Refused(why.into()));
            }
            Some(_) => {}
        }
        let (consent, commands) = git_write::judge(reader, repo, stop)?;
        if let Some(consent) = consent
            && !allowed(&consent.seal)
        {
            return Ok(End::AskRun(Box::new(consent)));
        }
        let args = args(repo, &plan);
        let mut ran = match push.place {
            Place::Worker => return Ok(End::Sign),
            Place::Terminal => self.in_terminal(&args, progress, true)?,
            Place::NoTerminal => self.talk_alone(&args, progress)?,
        };
        if !ran.started {
            let why = t("멈춤: push하지 않음", "Stopped: nothing was pushed");
            return Ok(End::Refused(why.into()));
        }
        // (first: a login may be a word of the branch too)
        let answers = answers(&ran.text(), &plan);
        let mut secrets = secrets(plan.addresses.iter().map(|(address, _)| address));
        secrets.extend_from_slice(&commands.secrets);
        ran.hide(&secrets);
        let done = answers.iter().filter(|a| a.is_ok()).count();
        let clean = ran.code == Some(0) && !ran.stopped;
        let sent = answers.contains(&Ok(true));
        let refused = answers.into_iter().filter_map(Result::err);
        let refused: Vec<String> = refused.map(|told| without(told, &secrets)).collect();
        let ill = (!clean).then(|| no_talk(ran, &commands));
        if done == 0 {
            // (git ended well and said nothing of it: that is not known)
            return Ok(match ill {
                Some(End::Failed { why, said, record }) => End::Failed {
                    why: refused.first().map_or(why, |told| reason(told)),
                    said,
                    record,
                },
                Some(end) => end,
                None => End::Failed {
                    why: t(
                        "git이 결과를 알리지 않음: 원격을 직접 확인하세요",
                        "git did not tell what came of it: look at the remote",
                    )
                    .into(),
                    said: Vec::new(),
                    record: "no answer".into(),
                },
            });
        }
        let follows = plan.follow.then(|| {
            let mut args: Vec<OsString> = vec!["-C".into(), (&repo.top).into()];
            let to = format!(
                "--set-upstream-to=refs/remotes/{}/{}",
                plan.remote, plan.branch
            );
            args.extend(["branch".into(), to.into(), "--".into()]);
            args.push((&plan.branch).into());
            let ran = self.run(&args, &Progress::default());
            ran.is_ok_and(|ran| ran.code == Some(0))
        });
        Ok(End::Pushed(Box::new(Pushed {
            of: plan.addresses.len(),
            branch: plan.branch,
            remote: plan.remote,
            count: plan.count,
            done,
            sent,
            refused,
            follows,
            ill,
        })))
    }
}

/// Where git would connect to for an address in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Server,
    /// A repository on this computer, or on a drive of it: git starts the
    /// receiving side here, and that runs the hooks of that repository.
    Folder,
}

/// What `address` is for git, or why hdir does not use it. The setting is
/// not one that is asked about, but its value alone can start a program:
/// `name::x` starts `git-remote-name`.
pub fn kind(address: &str) -> Result<Kind, String> {
    kind_on(address, cfg!(windows))
}

fn kind_on(address: &str, windows: bool) -> Result<Kind, String> {
    let of_a_scheme = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    let end = address.find(|c| !of_a_scheme(c)).unwrap_or(address.len());
    let (scheme, rest) = address.split_at(end);
    if rest.starts_with("::") {
        return Err(crate::tr!(
            "주소가 프로그램 git-remote-{scheme}을(를) 실행하는 것이라 여기서 쓰지 않습니다. 터미널에서 하세요",
            "The address starts the program git-remote-{scheme}, so it is not used here. Use a terminal"
        ));
    }
    let wrong = || {
        t(
            "원격의 주소가 올바르지 않음",
            "The address of the remote is not valid",
        )
        .to_string()
    };
    // (ssh would take such a host for an option)
    let server = |from: &str| {
        let host = &from[..from.find(['/', ':']).unwrap_or(from.len())];
        // (the login may have a `:` in it)
        let whole = &from[..from.find('/').unwrap_or(from.len())];
        let last = whole.rsplit_once('@').map_or(host, |(_, host)| host);
        match [host, last]
            .iter()
            // (`\\?\C:\x`: git for Windows takes `\\?\C` for a server)
            .any(|h| h.is_empty() || h.starts_with(['-', '\\']))
        {
            true => Err(wrong()),
            false => Ok(Kind::Server),
        }
    };
    if address.is_empty() || address.starts_with('-') {
        return Err(wrong());
    }
    if let Some(after) = rest.strip_prefix("://") {
        // (`HTTPS://` is none that git knows: it starts `git-remote-HTTPS`)
        return match scheme {
            "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git" => server(after),
            "file" => Ok(Kind::Folder),
            _ => Err(crate::tr!(
                "hdir가 모르는 주소 {scheme}://는 쓰지 않습니다. 터미널에서 하세요",
                "hdir does not know addresses with {scheme}://, so it is not used here. Use a terminal"
            )),
        };
    }
    // `host:path`, but `C:\x` is a folder there
    let drive = windows && scheme.len() == 1 && rest.starts_with(':');
    let colon = address.find(':');
    // (git looks at `/` alone, on Windows too)
    let slash = address.find('/').unwrap_or(address.len());
    match colon {
        Some(colon) if colon < slash && !drive => server(address),
        _ => Ok(Kind::Folder),
    }
}

/// `address` to be read on the screen, without what logs in: `None` where it
/// is not clear which part that is.
pub fn without_login(address: &str) -> Option<String> {
    let Some((scheme, rest)) = address.split_once("://") else {
        return Some(address.into());
    };
    // (a folder: nobody logs in)
    if scheme.eq_ignore_ascii_case("file") {
        return Some(address.into());
    }
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    // a password with one of these in it is cut in two by that
    if path.contains('@') {
        return None;
    }
    // (a token may be there too)
    let (path, more) = match path.find(['?', '#']) {
        Some(at) => (&path[..at], "?…"),
        None => (path, ""),
    };
    let (login, host) = host.rsplit_once('@').unwrap_or(("", host));
    let login = match login.split_once(':') {
        _ if login.is_empty() => String::new(),
        // the name of a user at a server for ssh says where it goes
        None if scheme.to_ascii_lowercase().contains("ssh") => format!("{login}@"),
        _ => "…@".into(),
    };
    Some(format!("{scheme}://{login}{host}{path}{more}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ssh_of_windows_is_told_to_ask_nobody() {
        assert!(ask_nobody(None, false).is_empty());
        let force = ("SSH_ASKPASS_REQUIRE", "force".to_string());
        assert_eq!(
            ask_nobody(Some("C:/Windows"), true),
            std::slice::from_ref(&force)
        );
        let nobody = "C:/Windows/System32/hdir-asks-nobody".to_string();
        let want = [force, ("SSH_ASKPASS", nobody)];
        assert_eq!(ask_nobody(Some("C:\\Windows"), false), want);
    }

    /// As git and three kinds of ssh said it when they were measured.
    #[test]
    fn it_is_known_when_an_answer_was_wanted() {
        for said in [
            "fatal: could not read Username for 'http://h': terminal prompts disabled",
            "Host key verification failed.\nfatal: Could not read from remote repository.",
            "nobody@h: Permission denied (publickey,password,keyboard-interactive).",
            "fatal: Authentication failed for 'http://h/x/'",
        ] {
            assert!(wants_an_answer(said), "{said}");
        }
        for said in [
            "ssh: Could not resolve hostname h",
            "! [rejected] main -> main (fetch first)",
            "error: cannot open '.git/FETCH_HEAD': Permission denied",
            "hook: Permission denied (os error 13)",
            "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @\nHost key verification failed.",
        ] {
            assert!(!wants_an_answer(said), "{said}");
        }
    }

    #[test]
    fn what_is_said_of_nobody_is_left_out() {
        let said = "CreateProcessW failed error:2\nssh_askpass: posix_spawnp: No such file\nHost key verification failed.\nerror: cannot spawn C:/Windows/System32/hdir-asks-nobody: No such file\nfatal: x";
        assert_eq!(
            without_nobody(said),
            "Host key verification failed.\nfatal: x"
        );
        let proxy = "CreateProcessW failed error:2\nposix_spawnp: No such file";
        assert_eq!(without_nobody(proxy), proxy);
    }

    #[test]
    fn an_address_is_a_server_or_a_folder() {
        for server in [
            "https://h/x",
            "ssh://git@h:22/x",
            "git@h:x/y.git",
            "host:x",
            "https://user:-secret@h/x",
            "host:C:/x",
            r"foo\bar:x",
        ] {
            assert_eq!(kind_on(server, true), Ok(Kind::Server), "{server}");
        }
        for folder in [
            "../r.git",
            "/srv/r",
            "file:///srv/r",
            "./a:b",
            r"\\srv\r",
            "한글",
        ] {
            assert_eq!(kind_on(folder, true), Ok(Kind::Folder), "{folder}");
        }
        // a drive, or a host with a short name
        assert_eq!(kind_on(r"C:\r", true), Ok(Kind::Folder));
        assert_eq!(kind_on("c:r", true), Ok(Kind::Folder));
        assert_eq!(kind_on("c:r", false), Ok(Kind::Server));
    }

    #[test]
    fn an_address_that_starts_a_program_is_none() {
        for (address, name) in [
            ("foo::bar", "git-remote-foo"),
            ("ext::sh -c x", "git-remote-ext"),
        ] {
            assert!(kind(address).unwrap_err().contains(name));
        }
        assert!(kind("foo://h/x").unwrap_err().contains("foo://"));
        // git knows them in small letters alone, and starts `git-remote-HTTP`
        for address in ["HTTP://h/x", "Ssh://h/x", "FILE:///x"] {
            let scheme = address.split_once("//").unwrap().0;
            assert!(kind(address).unwrap_err().contains(scheme), "{address}");
        }
        for odd in [
            "",
            "--upload-pack=x",
            "::x",
            "-h:x",
            "git@-oProxyCommand=x:y",
            "ssh://-oProxyCommand=x/y",
            "ssh://git@-h/y",
            "https:///x",
            // (measured: no folder for git for Windows but a server for ssh)
            r"\\?\C:\r",
            r"\\.\C:\r",
        ] {
            assert!(kind(odd).is_err(), "{odd}");
        }
    }

    #[test]
    fn no_login_is_shown() {
        for (address, shown) in [
            ("https://h/x", "https://h/x"),
            ("https://user:secret@h/x", "https://…@h/x"),
            ("https://a@b:secret@h:8443/x", "https://…@h:8443/x"),
            ("https://h/x?token=secret", "https://h/x?…"),
            ("HTTPS://secret@h/x", "HTTPS://…@h/x"),
            ("SSH://git@h/x", "SSH://git@h/x"),
            ("ssh://git@h/x", "ssh://git@h/x"),
            ("ssh://git:secret@h/x", "ssh://…@h/x"),
            ("https://a@[::1]:80/b", "https://…@[::1]:80/b"),
            ("git@h:x", "git@h:x"),
            ("../r.git", "../r.git"),
            ("file:///me@work/r.git", "file:///me@work/r.git"),
        ] {
            assert_eq!(without_login(address).as_deref(), Some(shown), "{address}");
        }
        for unclear in [
            "https://user:sec/ret@h/x",
            "https://user:sec#ret@h/x",
            "https://user:sec?ret@h/x",
            "https://user:12/secret@h/x",
            "https://tok/en@h/x",
        ] {
            assert_eq!(without_login(unclear), None, "{unclear}");
        }
    }

    fn set(key: &str, value: &str) -> Setting {
        Setting {
            scope: b"local".to_vec(),
            key: key.into(),
            value: Some(value.into()),
        }
    }

    fn to(name: &str, follow: bool) -> Result<Target, String> {
        let name = name.into();
        Ok(Target::Remote { name, follow })
    }

    #[test]
    fn the_settings_say_which_remote() {
        let mut all = vec![set("remote.one.url", "u")];
        assert_eq!(target(&all, "main", None), to("one", true));
        all.push(set("remote.two.url", "u"));
        let both = vec!["one".to_string(), "two".to_string()];
        assert_eq!(target(&all, "main", None), Ok(Target::Ask(both)));
        assert_eq!(target(&all, "main", Some("two")), to("two", true));
        all.push(set("branch.main.remote", "one"));
        all.push(set("branch.main.merge", "refs/heads/main"));
        assert_eq!(target(&all, "main", None), to("one", false));
        all.push(set("remote.pushdefault", "two"));
        assert_eq!(target(&all, "main", None), to("two", false));
        let none = [set("remote.one.url", "u"), set("branch.main.remote", "one")];
        assert_eq!(target(&none, "main", None), to("one", true));
        // half of what it follows was set by the user: it stays
        let half = [
            set("remote.one.url", "u"),
            set("branch.main.merge", "refs/heads/x"),
        ];
        assert_eq!(target(&half, "main", None), to("one", false));
        let mut other = none.to_vec();
        other.push(set("remote.two.url", "u"));
        other.push(set("remote.pushdefault", "two"));
        assert_eq!(target(&other, "main", None), to("two", false));
        all.push(set("branch.main.pushremote", "one"));
        assert_eq!(target(&all, "main", None), to("one", false));
    }

    #[test]
    fn a_remote_that_is_none_and_a_branch_of_another_name_are_refused() {
        assert!(target(&[], "main", None).is_err());
        // an address in the place of a name, a name that git would take for
        // an option, and one that another program sends to
        let mut all = vec![set("remote.one.url", "u")];
        all.push(set("branch.main.remote", "https://h/x"));
        assert!(target(&all, "main", None).is_err());
        let odd = [set("remote.--mirror.url", "u")];
        assert!(target(&odd, "main", None).is_err());
        let all = [set("remote.one.url", "u"), set("remote.one.vcs", "x")];
        assert!(target(&all, "main", None).is_err());
        let all = [
            set("remote.one.url", "u"),
            set("branch.topic.remote", "one"),
            set("branch.topic.merge", "refs/heads/main"),
        ];
        let why = target(&all, "topic", None).unwrap_err();
        assert!(why.contains("refs/heads/main"), "{why}");
        // seven remotes are too many to ask about
        let all: Vec<Setting> = (0..7)
            .map(|i| set(&format!("remote.r{i}.url"), "u"))
            .collect();
        assert!(target(&all, "main", None).is_err());
    }

    fn some_plan(addresses: &[&str]) -> Plan {
        Plan {
            branch: "main".into(),
            oid: Oid::parse(&[b'a'; 40]).unwrap(),
            remote: "origin".into(),
            addresses: addresses
                .iter()
                .map(|a| (a.to_string(), Kind::Server))
                .collect(),
            elsewhere: false,
            old: None,
            count: 1,
            commits: Vec::new(),
            follow: true,
        }
    }

    #[test]
    fn what_git_said_of_the_branch_is_read_for_each_address() {
        let plan = some_plan(&["https://h/x"]);
        let name = format!("{}:refs/heads/main", "a".repeat(40));
        let said = format!(
            "To a\n*\t{name}\t[new branch]\nTo b\n!\t{name}\t[rejected] (fetch first)\n\
             !\tx:refs/heads/main\t[rejected]\nsome hook\nDone\n"
        );
        let told = answers(&said, &plan);
        assert_eq!(told, [Ok(true), Err("[rejected] (fetch first)".into())]);
        assert!(reason("[rejected] (fetch first)").contains("먼저 받아"));
        assert!(answers("Done\n", &plan).is_empty());
        let same = format!("=\t{name}\t[up to date]\n");
        assert_eq!(answers(&same, &plan), [Ok(false)]);
    }

    #[test]
    fn no_login_stays_in_what_git_said() {
        let plan = some_plan(&["https://me:tok:en@h/x?key=abc", "ssh://git@h/x"]);
        let said = "for 'https://me:tok:en@h/x?key=abc' and tok:en, key=abc, git ok";
        let mut ran = crate::git_do::Ran::ended(Some(1), said, false);
        ran.hide(&secrets(plan.addresses.iter().map(|(a, _)| a)));
        let text = ran.text().into_owned();
        assert!(!text.contains("tok") && !text.contains("abc"), "{text}");
        assert!(text.contains("h/x") && text.ends_with("git ok"), "{text}");
    }

    // ---- with git: the remotes are bare repositories in a temp folder ----

    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::gitstat::testgit::{alone, git};
    use std::path::Path;
    use std::time::Duration;
    use tempfile::TempDir;

    /// A repository with one commit, and `count` others that are its remotes
    /// `r0`, `r1`, ….
    fn with_remotes(count: usize) -> Option<(TempDir, Vec<TempDir>)> {
        let tmp = repo()?;
        write(tmp.path(), "a", "1");
        commit_all(tmp.path(), "one");
        git(tmp.path(), &["branch", "-M", "main"]);
        let bare = |i| {
            let bare = tempfile::tempdir().unwrap();
            git(bare.path(), &["init", "-q", "--bare"]);
            git(tmp.path(), &["remote", "add", &format!("r{i}"), &at(&bare)]);
            bare
        };
        let all = (0..count).map(bare).collect();
        Some((tmp, all))
    }

    fn at(dir: &TempDir) -> String {
        dir.path().to_str().unwrap().replace('\\', "/")
    }

    fn ask_git(dir: &Path, args: &[&str]) -> String {
        let mut cmd = std::process::Command::new("git");
        let out = cmd.envs(alone()).arg("-C").arg(dir).args(args).output();
        String::from_utf8_lossy(&out.unwrap().stdout).trim().into()
    }

    /// The branches and tags there.
    fn there(dir: &TempDir) -> Vec<String> {
        let all = ask_git(
            dir.path(),
            &["for-each-ref", "--format=%(refname) %(subject)"],
        );
        all.lines().map(String::from).collect()
    }

    fn carry(dir: &Path, push: Push, yes: bool) -> End {
        let r = reader();
        Writer::alone(Duration::from_secs(60)).carry_out(
            &r,
            &|stop| r.open(dir, &|_| true, stop),
            &Order::push(push),
            &|_| yes,
            &Progress::default(),
        )
    }

    fn planned(dir: &Path) -> Plan {
        match carry(dir, Push::default(), true) {
            End::AskPush(plan) => *plan,
            end => panic!("{end:?}"),
        }
    }

    fn go(dir: &Path, plan: Plan, place: Place) -> End {
        let plan = Some(plan);
        let remote = None;
        carry(
            dir,
            Push {
                remote,
                plan,
                place,
            },
            true,
        )
    }

    fn pushed(dir: &Path, place: Place) -> Pushed {
        match go(dir, planned(dir), place) {
            End::Pushed(done) => *done,
            end => panic!("{end:?}"),
        }
    }

    #[test]
    fn a_first_push_makes_the_branch_there_and_follows_it() {
        for place in [Place::NoTerminal, Place::Terminal] {
            let Some((tmp, bare)) = with_remotes(1) else {
                return;
            };
            let d = tmp.path();
            let plan = planned(d);
            assert_eq!((plan.old.clone(), plan.count, plan.follow), (None, 1, true));
            assert_eq!(plan.commits[0].subject, "one");
            assert_eq!(plan.addresses, [(at(&bare[0]), Kind::Folder)]);
            assert_eq!(there(&bare[0]), Vec::<String>::new());
            assert_eq!(
                go(d, plan, Place::Worker),
                End::Sign,
                "asked for a terminal"
            );
            assert_eq!(there(&bare[0]), Vec::<String>::new());
            let done = pushed(d, place);
            assert_eq!((done.done, done.of, done.follows), (1, 1, Some(true)));
            assert_eq!(done.ill, None);
            assert_eq!(there(&bare[0]), ["refs/heads/main one"]);
            let up = ask_git(d, &["rev-parse", "--abbrev-ref", "main@{upstream}"]);
            assert_eq!(up, "r0/main");
            // the next one: what is new alone, and nothing is noted again
            assert!(matches!(carry(d, Push::default(), true), End::Refused(_)));
            write(d, "a", "2");
            commit_all(d, "two");
            let plan = planned(d);
            assert_eq!(
                (plan.count, plan.follow, plan.old.is_some()),
                (1, false, true)
            );
            assert_eq!(plan.commits.len(), 1);
            assert_eq!(pushed(d, place).follows, None);
            assert_eq!(there(&bare[0]), ["refs/heads/main two"]);
        }
    }

    #[test]
    fn nothing_goes_when_it_is_not_what_was_asked_about() {
        let Some((tmp, bare)) = with_remotes(2) else {
            return;
        };
        let d = tmp.path();
        git(d, &["config", "remote.pushDefault", "r0"]);
        let plan = planned(d);
        write(d, "a", "2");
        commit_all(d, "two");
        assert!(matches!(go(d, plan, Place::NoTerminal), End::Refused(_)));
        let plan = planned(d);
        git(d, &["config", "remote.r0.pushurl", &at(&bare[1])]);
        assert!(matches!(go(d, plan, Place::NoTerminal), End::Refused(_)));
        for bare in &bare {
            assert_eq!(there(bare), Vec::<String>::new());
        }
        // where it really goes is what is told
        let plan = planned(d);
        assert_eq!(plan.addresses, [(at(&bare[1]), Kind::Folder)]);
        assert!(plan.elsewhere);
        git(d, &["config", "--unset", "remote.r0.pushurl"]);
        let key = format!("url.{}.pushInsteadOf", at(&bare[1]));
        git(d, &["config", &key, &at(&bare[0])]);
        assert_eq!(planned(d).addresses, [(at(&bare[1]), Kind::Folder)]);
    }

    #[test]
    fn several_remotes_are_asked_about() {
        let Some((tmp, bare)) = with_remotes(2) else {
            return;
        };
        let d = tmp.path();
        let names = vec!["r0".to_string(), "r1".to_string()];
        assert_eq!(carry(d, Push::default(), true), End::AskRemote(names));
        let mut push = Push {
            remote: Some("r1".into()),
            ..Default::default()
        };
        let End::AskPush(plan) = carry(d, push.clone(), true) else {
            panic!("no question");
        };
        push.plan = Some(*plan);
        push.place = Place::NoTerminal;
        assert!(matches!(carry(d, push, true), End::Pushed(_)));
        assert_eq!(there(&bare[0]), Vec::<String>::new());
        assert_eq!(there(&bare[1]), ["refs/heads/main one"]);
    }

    /// Somebody else pushed since: git refuses, also where the settings of the
    /// remote have a `+`; once that was seen, hdir does.
    #[test]
    fn what_is_there_is_never_written_over() {
        let Some((tmp, bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        pushed(d, Place::NoTerminal);
        git(
            d,
            &["config", "remote.r0.push", "+refs/heads/*:refs/heads/*"],
        );
        let seen = ask_git(d, &["rev-parse", "HEAD"]);
        write(d, "b", "theirs");
        commit_all(d, "theirs");
        git(d, &["push", "-q", &at(&bare[0]), "HEAD:main"]);
        // (git notes a push to the address of a remote as seen)
        git(d, &["update-ref", "refs/remotes/r0/main", &seen]);
        git(d, &["reset", "-q", "--hard", &seen]);
        write(d, "c", "ours");
        commit_all(d, "ours");
        let End::Failed { why, .. } = go(d, planned(d), Place::NoTerminal) else {
            panic!("it went");
        };
        assert!(why.contains("먼저 받아"), "{why}");
        assert_eq!(there(&bare[0]), ["refs/heads/main theirs"]);
        git(d, &["fetch", "-q", "r0"]);
        let End::Refused(why) = carry(d, Push::default(), true) else {
            panic!("a question");
        };
        assert!(why.contains("1개"), "{why}");
    }

    #[test]
    fn no_tag_goes_along() {
        let Some((tmp, bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        git(d, &["config", "push.followTags", "true"]);
        git(d, &["tag", "-a", "v1", "-m", "v1"]);
        pushed(d, Place::NoTerminal);
        assert_eq!(there(&bare[0]), ["refs/heads/main one"]);
    }

    fn hook(dir: &Path, name: &str, script: &str) {
        let path = dir.join("hooks").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn one_of_two_addresses_that_refuses_is_told() {
        let Some((tmp, bare)) = with_remotes(2) else {
            return;
        };
        let d = tmp.path();
        git(d, &["config", "remote.pushDefault", "r0"]);
        for bare in &bare {
            git(d, &["config", "--add", "remote.r0.pushurl", &at(bare)]);
        }
        hook(bare[1].path(), "pre-receive", "cat > /dev/null; exit 1");
        assert_eq!(planned(d).addresses.len(), 2);
        let done = pushed(d, Place::NoTerminal);
        assert_eq!((done.done, done.of), (1, 2));
        assert_eq!(done.refused.len(), 1);
        assert!(matches!(done.ill, Some(End::Failed { .. })), "{done:?}");
        assert_eq!(there(&bare[0]), ["refs/heads/main one"]);
        assert_eq!(there(&bare[1]), Vec::<String>::new());
    }

    /// The other side's hooks write where git does: what they say is shown,
    /// and none of it is recorded. A lock of the index is not the reason.
    #[test]
    fn a_refusal_is_told_and_no_word_of_a_hook_is_recorded() {
        let Some((tmp, bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        let script = "cat > /dev/null; echo 'fatal: GEHEIM' >&2; exit 1";
        hook(bare[0].path(), "pre-receive", script);
        write(d, ".git/index.lock", "");
        for place in [Place::NoTerminal, Place::Terminal] {
            let End::Failed { why, record, .. } = go(d, planned(d), place) else {
                panic!("not told");
            };
            assert!(why.contains("rejected"), "{why}");
            assert!(!record.contains("GEHEIM"), "{record}");
        }
    }

    #[test]
    fn a_login_that_is_a_word_of_the_branch_does_not_hide_the_answer() {
        let Some((tmp, bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        git(d, &["checkout", "-q", "-b", "alice/fix"]);
        // (in the place of ssh: the bare repository, whatever the address)
        let ssh = format!("f() {{ git-receive-pack '{}'; }}; f", at(&bare[0]));
        git(d, &["config", "core.sshCommand", &ssh]);
        git(d, &["config", "ssh.variant", "simple"]);
        git(d, &["config", "remote.r0.url", "ssh://x:alice@h/x"]);
        let done = pushed(d, Place::NoTerminal);
        assert_eq!((done.done, done.sent, &done.ill), (1, true, &None));
        assert_eq!(there(&bare[0]), ["refs/heads/alice/fix one"]);
    }

    /// A hook of the other side that writes where git does is taken for git.
    #[test]
    fn no_word_of_a_hook_of_the_other_side_is_recorded() {
        let Some((tmp, bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        let script = "cat > /dev/null; echo 'fatal: GEHEIM' >&2; exit 1";
        hook(bare[0].path(), "reference-transaction", script);
        let end = go(d, planned(d), Place::NoTerminal);
        let End::Failed { said, record, .. } = end else {
            panic!("{end:?}");
        };
        assert!(said.iter().any(|l| l.contains("GEHEIM")), "{said:?}");
        assert!(!record.contains("GEHEIM"), "{record}");
    }

    /// (git 2.54 repeats a proxy that it cannot use; nobody listens there)
    #[test]
    fn no_login_of_a_proxy_is_in_what_is_told() {
        let Some((tmp, _bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        git(d, &["config", "remote.r0.url", "https://127.0.0.1:1/x"]);
        let proxy = "http://me:SECRETPW@127.0.0.1:1?token=QSECRET";
        git(d, &["config", "http.proxy", proxy]);
        let end = go(d, planned(d), Place::NoTerminal);
        assert!(matches!(end, End::Failed { .. }), "{end:?}");
        assert!(!format!("{end:?}").contains("SECRET"), "{end:?}");
    }

    #[test]
    fn an_address_that_git_itself_refuses_is_not_repeated() {
        let Some((tmp, _bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        git(
            d,
            &["config", "remote.r0.url", "https://token99:geheim@h/x"],
        );
        git(d, &["config", "transfer.credentialsInUrl", "die"]);
        // (git before 2.37 does not know that, and refuses nothing)
        let asked = std::process::Command::new("git")
            .envs(alone())
            .arg("-C")
            .arg(d)
            .args(["remote", "get-url", "--push", "--all", "--", "r0"])
            .output()
            .unwrap();
        if asked.status.success() {
            return;
        }
        let End::Refused(why) = carry(d, Push::default(), true) else {
            panic!("not refused");
        };
        assert!(!why.contains("token99") && !why.contains("geheim"), "{why}");
    }

    /// A terminal of its own shows all that git says as one: what came of the
    /// push is read from a file, whatever the names on the way.
    #[test]
    fn a_push_on_another_terminal_tells_what_came_of_it() {
        let Some((tmp, _)) = with_remotes(0) else {
            return;
        };
        let d = tmp.path();
        let odd = tmp.path().join("a %PATH% & b^c's!");
        std::fs::create_dir(&odd).unwrap();
        git(&odd, &["init", "-q", "--bare"]);
        git(d, &["remote", "add", "r0", odd.to_str().unwrap()]);
        let push = Push {
            plan: Some(planned(d)),
            place: Place::Terminal,
            ..Default::default()
        };
        let r = reader();
        let mut progress = Progress::default();
        progress.terminal = Some(std::sync::Arc::new(|argv, set, without| {
            let mut cmd = std::process::Command::new(&argv[0]);
            cmd.args(&argv[1..]);
            for name in without {
                cmd.env_remove(name);
            }
            cmd.envs(set.iter().map(|(name, value)| (name, value)));
            let out = cmd.output().map_err(|e| e.to_string())?;
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "",
                "it is in the file"
            );
            Ok(out.status.code())
        }));
        let end = Writer::alone(Duration::from_secs(60)).carry_out(
            &r,
            &|stop| r.open(d, &|_| true, stop),
            &Order::push(push),
            &|_| true,
            &progress,
        );
        let End::Pushed(done) = end else {
            panic!("{end:?}")
        };
        assert_eq!((done.done, done.of, done.ill), (1, 1, None));
    }

    #[test]
    fn a_push_that_is_stopped_before_git_runs_sent_nothing() {
        let Some((tmp, bare)) = with_remotes(1) else {
            return;
        };
        let d = tmp.path();
        let push = Push {
            plan: Some(planned(d)),
            place: Place::Terminal,
            ..Default::default()
        };
        let r = reader();
        let mut progress = Progress::default();
        progress.ready = Some(Box::new(|| false));
        let end = Writer::alone(Duration::from_secs(60)).carry_out(
            &r,
            &|stop| r.open(d, &|_| true, stop),
            &Order::push(push),
            &|_| true,
            &progress,
        );
        assert!(matches!(end, End::Refused(_)), "{end:?}");
        assert_eq!(there(&bare[0]), Vec::<String>::new());
    }

    /// The settings and hooks of the repository run nothing before the user
    /// was asked about them; the same push runs them after a yes.
    #[test]
    fn nothing_of_the_repository_runs_before_the_question_about_it() {
        let baits = ["remote.r0.receivepack", "hook"];
        for bait in baits {
            let Some((tmp, bare)) = with_remotes(1) else {
                return;
            };
            let d = tmp.path();
            let trace = tempfile::tempdir().unwrap();
            let ran = trace.path().join("ran");
            let touch = format!("echo x > '{}/ran'", at(&trace));
            match bait {
                "hook" => hook(
                    &d.join(".git"),
                    "pre-push",
                    &format!("cat > /dev/null; {touch}"),
                ),
                key => git(d, &["config", key, &format!("{touch}; git-receive-pack")]),
            }
            let plan = Some(planned(d));
            assert!(!ran.exists(), "{bait}: reading ran it");
            for place in [Place::Worker, Place::NoTerminal, Place::Terminal] {
                let (remote, plan) = (None, plan.clone());
                let end = carry(
                    d,
                    Push {
                        remote,
                        plan,
                        place,
                    },
                    false,
                );
                assert!(matches!(end, End::AskRun(_)), "{bait}: {end:?}");
            }
            assert!(!ran.exists(), "{bait}: it ran before the yes");
            assert_eq!(there(&bare[0]), Vec::<String>::new());
            pushed(d, Place::NoTerminal);
            assert!(ran.exists(), "{bait}: it is no bait");
        }
        // these need a server to run: they are asked about all the same
        let others = [
            "core.sshCommand",
            "ssh.variant",
            "credential.helper",
            "core.askPass",
            "push.gpgSign",
            "push.recurseSubmodules",
            "push.pushOption",
        ];
        for key in others {
            let Some((tmp, _bare)) = with_remotes(1) else {
                return;
            };
            git(tmp.path(), &["config", key, "no"]);
            let push = Push {
                plan: Some(planned(tmp.path())),
                ..Default::default()
            };
            let end = carry(tmp.path(), push, false);
            assert!(matches!(end, End::AskRun(_)), "{key}: {end:?}");
        }
    }

    #[test]
    fn an_address_that_cannot_be_shown_is_refused() {
        let Some((tmp, _bare)) = with_remotes(1) else {
            return;
        };
        let odd = [
            "foo::x",
            r"a\@-h:/x",
            "ext::sh -c x",
            "x://h/y",
            "ssh://-x/y",
            "a\nb",
            "https://h/\u{202e}x",
        ];
        for address in odd {
            git(tmp.path(), &["config", "remote.r0.url", address]);
            let end = carry(tmp.path(), Push::default(), true);
            assert!(matches!(end, End::Refused(_)), "{address:?}: {end:?}");
        }
    }

    #[test]
    fn no_branch_and_no_commit_are_told() {
        let Some((tmp, _bare)) = with_remotes(1) else {
            return;
        };
        git(tmp.path(), &["checkout", "-q", "--detach"]);
        assert!(matches!(
            carry(tmp.path(), Push::default(), true),
            End::Refused(_)
        ));
        let Some(new) = repo() else { return };
        assert!(matches!(
            carry(new.path(), Push::default(), true),
            End::Refused(_)
        ));
    }
}
