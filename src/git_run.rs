//! Reading a repository for the Git pane (HDIR-329): the commands of
//! [`crate::git`] run one after another on the caller's thread (a worker,
//! never the UI), each with a limit and a way to give it up, and why a
//! repository cannot be shown. Nothing here changes a repository or runs a
//! program it names; see `docs/git.md`.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::git::{self, Branch, Change, Commit, Oid, Stash, Status};
use crate::git_trust::Seal;
use crate::gitcloud::{self, Ask, Budget, Halt};
use crate::gitstat::{self, Done, RunError};
use crate::i18n::t;

/// The most time and output of one command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub time: Duration,
    pub out: usize,
}

const MIB: usize = 1024 * 1024;
/// Status and the list of tracked files: they look at every file.
pub const WIDE: Limits = Limits {
    time: Duration::from_secs(15),
    out: 8 * MIB,
};
pub const PLAIN: Limits = Limits {
    time: Duration::from_secs(10),
    out: 8 * MIB,
};
/// A content: what the compare screen takes; more is cut, which tells it.
pub const CONTENT: Limits = Limits {
    time: Duration::from_secs(10),
    out: crate::diff::MAX_BYTES as usize,
};

/// Is the answer no longer wanted?
pub type Stop<'a> = &'a dyn Fn() -> bool;

/// Runs git with these arguments.
pub type Run = Arc<dyn Fn(&[OsString], Limits, Stop<'_>) -> Result<Done, RunError> + Send + Sync>;

/// The git found on the PATH, which never asks anything on a terminal. Its
/// messages are in English: some reasons are known by their text alone.
pub fn system_run() -> Run {
    run_with(Vec::new())
}

fn run_with(more: Vec<(OsString, OsString)>) -> Run {
    let envs = [
        ("GIT_TERMINAL_PROMPT", "0"),
        ("LC_ALL", "C"),
        // no `info/grafts`, which gives commits other parents
        ("GIT_GRAFT_FILE", "/dev/null"),
    ];
    let mut envs: Vec<(OsString, OsString)> = envs.map(|(k, v)| (k.into(), v.into())).into();
    envs.extend(more);
    Arc::new(move |args, limits, stop| {
        let program = gitstat::git_program().ok_or(RunError::Missing)?;
        let limits = (limits.time, limits.out);
        gitstat::run_until(program.as_os_str(), args, limits, &envs, true, stop)
    })
}

/// Why there is nothing to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    NoGit,
    NotRepo,
    /// A bare repository, or a folder inside `.git`.
    NoWorkTree,
    /// The folder is another user's, and git refuses it.
    Owner,
    /// The repository's own settings have keys that are not known to be
    /// harmless.
    Settings(Refused),
    /// Its settings make git take this folder for the work tree, which is
    /// not where the repository is: its files would be shown and changed.
    Elsewhere(PathBuf),
    /// The repository read before is gone; its folder is inside this one.
    Gone(PathBuf),
    Cloud(Halt),
    TimedOut,
    /// See [`RunError::NoEnd`].
    NoEnd,
    /// Nobody waits for the answer.
    Stopped,
    /// What a write would run is not known, so nothing is written: why.
    Unsure(String),
    /// git's own words.
    Failed(String),
}

/// See [`Trouble::Settings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The names, to show: a value may be a secret.
    pub keys: Vec<String>,
    /// What the user may say yes to, and git's folder. `None`: not even then
    /// (what the settings are is not known, or a filter cannot be switched
    /// off).
    pub ask: Option<(PathBuf, Seal)>,
    /// The top of its work tree.
    pub top: PathBuf,
    /// There were more settings than were read.
    pub cut: bool,
}

impl Trouble {
    pub fn text(&self) -> String {
        match self {
            Trouble::NoGit => t("git이 PATH에 없습니다", "git is not on the PATH").into(),
            Trouble::NotRepo => t(
                "이 폴더는 git 저장소가 아닙니다",
                "This folder is not in a git repository",
            )
            .into(),
            Trouble::NoWorkTree => t(
                "작업 폴더가 없는 저장소입니다 (bare, 또는 .git 안)",
                "A repository without a work tree here (bare, or inside .git)",
            )
            .into(),
            Trouble::Owner => t(
                "폴더의 주인이 다른 사용자라 git이 열지 않습니다 (git의 safe.directory)",
                "git does not open it: the folder belongs to another user (git's safe.directory)",
            )
            .into(),
            Trouble::Settings(refused) if refused.keys.is_empty() => t(
                "저장소의 설정이 너무 많아 다 확인할 수 없으므로 열지 않습니다",
                "Not opened: the repository has too many settings to look at them all",
            )
            .into(),
            Trouble::Settings(refused) => {
                let mut text = crate::tr!(
                    "저장소 설정에 모르는 키가 있어 열지 않습니다: {}",
                    "Not opened: the repository's settings have keys hdir does not know: {}",
                    refused.keys.join(", ")
                );
                if refused.cut {
                    text += t(
                        " (더 있음: 설정이 많아 일부만 읽음)",
                        " (there are more: too many settings, some read)",
                    );
                }
                text
            }
            Trouble::Elsewhere(top) => crate::tr!(
                "저장소의 설정이 다른 폴더를 작업 폴더로 가리켜 열지 않습니다: {}",
                "Not opened: the repository's settings name another folder as its work tree: {}",
                shown(&top.to_string_lossy())
            ),
            Trouble::Gone(around) => crate::tr!(
                "저장소가 없어졌습니다. 그 자리는 이제 다른 저장소의 안입니다: {}",
                "The repository is gone, and its folder is inside another one now: {}",
                shown(&around.to_string_lossy())
            ),
            Trouble::Cloud(Halt::NotDownloaded) => t(
                "내려받지 않은 git 파일이 있습니다",
                "Files of git are not downloaded",
            )
            .into(),
            Trouble::Cloud(Halt::TooMany) => t(
                "내려받았는지 확인할 파일이 너무 많습니다",
                "Too many files to check whether they are downloaded",
            )
            .into(),
            Trouble::Cloud(Halt::Unknown | Halt::Stopped) => t(
                "내려받았는지 확인할 수 없는 파일이 있습니다",
                "Whether some files are downloaded could not be checked",
            )
            .into(),
            Trouble::TimedOut => t(
                "git이 제시간에 답하지 않았습니다",
                "git did not answer in time",
            )
            .into(),
            Trouble::NoEnd => t(
                "git은 끝났지만 답이 끝까지 오지 않았습니다. 다시 읽어 보세요",
                "git ended, but not all of its answer came. Read it again",
            )
            .into(),
            Trouble::Stopped => t("멈췄습니다", "Stopped").into(),
            Trouble::Unsure(why) => crate::tr!(
                "실행될 것을 확인할 수 없어 바꾸지 않습니다: {}",
                "Not changed, what would run is not known: {}",
                shown(why)
            ),
            Trouble::Failed(why) => crate::tr!("git 오류: {why}", "git failed: {why}"),
        }
    }
}

impl From<RunError> for Trouble {
    fn from(e: RunError) -> Trouble {
        match e {
            RunError::Missing => Trouble::NoGit,
            RunError::NotStarted(why) => Trouble::Failed(shown(&why)),
            RunError::TimedOut => Trouble::TimedOut,
            RunError::NoEnd => Trouble::NoEnd,
            RunError::Stopped => Trouble::Stopped,
        }
    }
}

impl From<Halt> for Trouble {
    fn from(why: Halt) -> Trouble {
        match why {
            Halt::Stopped => Trouble::Stopped,
            why => Trouble::Cloud(why),
        }
    }
}

/// What git or a repository says, safe to draw and not too long.
fn shown(s: &str) -> String {
    crate::compare_view::sanitize_upto(s, 200)
}

/// The line of git's stderr that tells why.
fn reason(done: &Done) -> String {
    reason_in(&done.err, done.code)
}

/// What git itself gives as the reason in `err`. A hook or a filter may write
/// such a line too.
pub(crate) fn told_in(err: &str) -> Option<String> {
    let mut lines = err.lines().map(str::trim);
    lines
        .find_map(|l| l.strip_prefix("fatal: ").or(l.strip_prefix("error: ")))
        .map(shown)
}

pub(crate) fn reason_in(err: &[u8], code: Option<i32>) -> String {
    let err = String::from_utf8_lossy(err);
    let mut lines = err.lines().map(str::trim).filter(|l| !l.is_empty());
    match (told_in(&err).or_else(|| lines.next().map(shown)), code) {
        (Some(line), _) => line,
        (None, Some(code)) => crate::tr!("종료 코드 {code}", "exit code {code}"),
        (None, None) => t("신호로 끝남", "ended by a signal").into(),
    }
}

/// Why git found no work tree.
fn not_opened(done: &Done) -> Trouble {
    let err = String::from_utf8_lossy(&done.err);
    if err.contains("dubious ownership") {
        Trouble::Owner
    } else if done.out.starts_with(b"false") || err.contains("must be run in a work tree") {
        Trouble::NoWorkTree
    } else if err.contains("not a git repository") {
        Trouble::NotRepo
    } else {
        Trouble::Failed(reason(done))
    }
}

/// The names of `settings`, each once. A part of a name may be an address
/// with a login in it (`http.<address>.extraheader`): that is left out.
fn shown_keys(settings: &[gitstat::Setting]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for s in settings {
        let key = shown_key(&s.key);
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// The name of a setting, safe to draw and without a login.
pub(crate) fn shown_key(key: &[u8]) -> String {
    let mut key = String::from_utf8_lossy(key).into_owned();
    if let Some(at) = key.rfind('@') {
        let from = login_at(&key[..at]);
        key.replace_range(from..at, "…");
    }
    shown(&key)
}

/// Where the login starts in `head`, a key up to its last `@`: behind the
/// scheme of the address, or behind the section when it has none.
fn login_at(head: &str) -> usize {
    let part = head.find('.').map_or(0, |dot| dot + 1);
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.');
    match head[part..].find("://") {
        Some(n) if head[part..part + n].chars().all(plain) => part + n + 3,
        _ => part,
    }
}

/// What git is in the middle of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Doing {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Bisect,
}

/// A repository that may be read. Opened anew for each reload: its settings
/// may have changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The top of the work tree.
    pub top: PathBuf,
    /// git's folder of this work tree.
    pub own: PathBuf,
    /// The user's filter drivers, switched off while reading.
    filters: Vec<String>,
    /// In a cloud folder: files are asked about before git reads them.
    synced: bool,
}

impl Repo {
    pub fn doing(&self) -> Option<Doing> {
        let there = |name: &str| std::fs::symlink_metadata(self.own.join(name)).is_ok();
        if there("rebase-merge") || there("rebase-apply") {
            Some(Doing::Rebase)
        } else if there("MERGE_HEAD") {
            Some(Doing::Merge)
        } else if there("CHERRY_PICK_HEAD") {
            Some(Doing::CherryPick)
        } else if there("REVERT_HEAD") {
            Some(Doing::Revert)
        } else {
            there("BISECT_LOG").then_some(Doing::Bisect)
        }
    }
}

/// What git says about a secret `.env` file (via [`Reader::check_env_git`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum EnvGitStatus {
    #[default]
    NotRepo,
    Ignored,
    NotIgnored {
        repo_top: PathBuf,
        rel: PathBuf,
    },
    Tracked {
        repo_top: PathBuf,
        rel: PathBuf,
    },
    Untrusted,
    Unknown,
}

/// A list, and whether git had more than was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed<T> {
    pub items: Vec<T>,
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Bytes(Vec<u8>),
    /// Over [`crate::diff::MAX_BYTES`].
    TooLarge,
    /// git cannot give it: not on this computer (a partial clone; it is not
    /// fetched) or damaged. git says the same of both.
    Unavailable,
}

pub struct Reader {
    run: Run,
    ask: Option<Ask>,
}

impl Reader {
    pub fn system() -> Reader {
        Reader::new(system_run(), Ask::on(crate::cloud::here()))
    }

    pub fn new(run: Run, ask: Option<Ask>) -> Reader {
        Reader { run, ask }
    }

    /// The repository of `dir`, when its own settings are known to be
    /// harmless, or `trusted` has the user's yes for them.
    pub fn open(
        &self,
        dir: &Path,
        trusted: &dyn Fn(&Seal) -> bool,
        stop: Stop,
    ) -> Result<Repo, Trouble> {
        let synced = match &self.ask {
            Some(ask) => gitcloud::in_cloud(dir, ask)?,
            None => false,
        };
        if synced {
            // git goes by the real folder, a panel by a link to it
            self.asked(stop, |ask, b| {
                gitcloud::check_repository(&crate::cloud::resolved(dir), ask, b)
            })?;
        }
        let probe = (self.run)(&git::probe_args(dir), PLAIN, stop)?;
        if probe.code != Some(0) {
            return Err(not_opened(&probe));
        }
        let Some((top, own)) = git::parse_probe(&probe.out) else {
            return Err(Trouble::NoWorkTree);
        };
        let (top, own) = (PathBuf::from(top), PathBuf::from(own));
        if !self.found_at(&top, &own, stop)? {
            return Err(Trouble::Elsewhere(top));
        }
        // at the top, where the commands run: an `includeIf` goes by the way
        // git came to the repository
        let settings = self.ok(&gitstat::settings_args(&top), PLAIN, stop)?;
        let refused = gitstat::refused_settings(&settings.out);
        if settings.truncated || !refused.is_empty() {
            let seal = Seal::of(&own, &refused);
            if settings.truncated || !trusted(&seal) {
                let ask = (!settings.truncated).then_some((own, seal));
                let keys = shown_keys(&refused);
                return Err(Trouble::Settings(Refused {
                    keys,
                    ask,
                    top,
                    cut: settings.truncated,
                }));
            }
        }
        let filters = (self.run)(&gitstat::filters_args(&top), PLAIN, stop)?;
        let names = match filters.code {
            // no such key
            Some(1) => Some(Vec::new()),
            Some(0) => gitstat::parse_filter_names(&filters.out),
            _ => return Err(Trouble::Failed(reason(&filters))),
        };
        // a name that cannot be switched off
        let filters = names.ok_or_else(|| {
            let keys = vec!["filter.*".into()];
            Trouble::Settings(Refused {
                keys,
                ask: None,
                top: top.clone(),
                cut: false,
            })
        })?;
        Ok(Repo {
            top,
            own,
            filters,
            synced,
        })
    }

    /// Does git find the repository `own` at `top` too? The commands run
    /// there, and `core.worktree` can name any folder, also one that is in
    /// another repository, whose settings nobody has looked at.
    fn found_at(&self, top: &Path, own: &Path, stop: Stop) -> Result<bool, Trouble> {
        let probe = (self.run)(&git::probe_args(top), PLAIN, stop)?;
        let found = (probe.code == Some(0)).then(|| git::parse_probe(&probe.out));
        Ok(found.flatten().is_some_and(|(_, there)| {
            crate::cloud::resolved(Path::new(&there)) == crate::cloud::resolved(own)
        }))
    }

    /// The status, and how many files were left out of it because they are
    /// not downloaded.
    pub fn status(&self, repo: &Repo, stop: Stop) -> Result<(Status, usize), Trouble> {
        let left_out = if repo.synced {
            self.left_out(repo, stop)?
        } else {
            Vec::new()
        };
        let args = git::status_args(&repo.top, &repo.filters, &left_out);
        let done = self.ok(&args, WIDE, stop)?;
        let status = git::parse_status(&done.out, done.truncated);
        Ok((status, left_out.len()))
    }

    /// How many tracked files are not downloaded.
    pub fn not_here(&self, repo: &Repo, stop: Stop) -> Result<usize, Trouble> {
        if !repo.synced {
            return Ok(0);
        }
        Ok(self.left_out(repo, stop)?.len())
    }

    /// The tracked files that git must not read now.
    fn left_out(&self, repo: &Repo, stop: Stop) -> Result<Vec<OsString>, Trouble> {
        self.asked(stop, |ask, b| gitcloud::check_repository(&repo.top, ask, b))?;
        let done = self.ok(&git::tracked_args(&repo.top, &repo.filters), WIDE, stop)?;
        if done.truncated {
            return Err(Trouble::Cloud(Halt::TooMany));
        }
        let (paths, submodules) = git::parse_tracked(&done.out);
        let bare = git::status_args(&repo.top, &repo.filters, &[]);
        let taken = bare.iter().map(|a| gitcloud::arg_units(a)).sum();
        self.asked(stop, |ask, b| {
            let away = gitcloud::tracked_away(&repo.top, &paths, taken, ask, b)?;
            // git reads which commit each submodule is at
            for sub in &submodules {
                gitcloud::check_repository(&repo.top.join(sub), ask, b)?;
            }
            Ok(away)
        })
    }

    /// How many of `paths` git would have downloaded to read them.
    pub fn away(&self, repo: &Repo, paths: &[OsString], stop: Stop) -> Result<usize, Trouble> {
        if !repo.synced {
            return Ok(0);
        }
        let mut listed = Vec::new();
        for path in paths {
            listed.extend_from_slice(&crate::platform::os_bytes(path));
            listed.push(0);
        }
        let away = self.asked(stop, |ask, b| {
            gitcloud::tracked_away(&repo.top, &listed, 0, ask, b)
        })?;
        Ok(away.len())
    }

    /// See [`git::raw_args`].
    pub(crate) fn raw_args(&self, repo: &Repo, ask: &[&str]) -> Vec<OsString> {
        git::raw_args(&repo.top, &repo.filters, ask)
    }

    /// Asks for the files of the folder `path` that are not tracked, one
    /// that is a repository as itself, with a `/`.
    pub fn untracked_args(&self, repo: &Repo, path: &OsStr) -> Vec<OsString> {
        git::untracked_args(&repo.top, &repo.filters, path)
    }

    /// See [`git::ignored_args`].
    pub(crate) fn ignored_args(&self, repo: &Repo, path: &OsStr) -> Vec<OsString> {
        git::ignored_args(&repo.top, &repo.filters, path)
    }

    /// Check whether a secret `.env` file at `file_path` (inside `dir`) is
    /// ignored by `.gitignore` or already tracked by git, going through
    /// [`Reader::open`] and [`crate::git_trust`] so untrusted repo configs
    /// (e.g. `fsmonitor`) can never execute programs.
    pub fn check_env_git(
        &self,
        dir: &Path,
        file_path: &Path,
        config_dir: Option<&Path>,
        stop: Stop,
    ) -> EnvGitStatus {
        let trusted = config_dir
            .map(|c| crate::git_trust::load(c, crate::git_trust::Kind::Look))
            .unwrap_or_default();
        let repo = match self.open(dir, &|seal| trusted.contains(seal), stop) {
            Ok(r) => r,
            Err(Trouble::NotRepo | Trouble::NoGit | Trouble::NoWorkTree) => {
                return EnvGitStatus::NotRepo;
            }
            Err(Trouble::Settings(_)) => return EnvGitStatus::Untrusted,
            Err(_) => return EnvGitStatus::Unknown,
        };
        let top_real = crate::cloud::resolved(&repo.top);
        let dir_real = crate::cloud::resolved(dir);
        let name = match file_path.file_name() {
            Some(n) => n,
            None => return EnvGitStatus::Unknown,
        };
        let full = dir_real.join(name);
        let Ok(rel) = full.strip_prefix(&top_real) else {
            return EnvGitStatus::Unknown;
        };
        let rel_buf = rel.to_path_buf();
        #[cfg(windows)]
        let rel_arg_owned = OsString::from(rel_buf.to_string_lossy().replace('\\', "/"));
        #[cfg(windows)]
        let rel_arg = rel_arg_owned.as_os_str();
        #[cfg(not(windows))]
        let rel_arg = rel_buf.as_os_str();
        let tracked_args = git::tracked_path_args(&repo.top, &repo.filters, rel_arg);
        match self.ok(&tracked_args, PLAIN, stop) {
            Ok(done) if !done.out.is_empty() => {
                return EnvGitStatus::Tracked {
                    repo_top: repo.top,
                    rel: rel_buf,
                };
            }
            Err(_) => return EnvGitStatus::Unknown,
            Ok(_) => {}
        }
        // `ls-files` lists files that are there; of one still to be made,
        // only `check-ignore` can tell
        let there = std::fs::symlink_metadata(&full).is_ok();
        let ignored = if there {
            self.ok(&self.ignored_args(&repo, rel_arg), PLAIN, stop)
                .map(|done| !done.out.is_empty())
                .ok()
        } else {
            let args = git::check_ignore_args(&repo.top, &repo.filters, rel_arg);
            match (self.run)(&args, PLAIN, stop).map(|done| done.code) {
                Ok(Some(0)) => Some(true),
                Ok(Some(1)) => Some(false),
                _ => None,
            }
        };
        match ignored {
            Some(true) => EnvGitStatus::Ignored,
            Some(false) => EnvGitStatus::NotIgnored {
                repo_top: repo.top,
                rel: rel_buf,
            },
            None => EnvGitStatus::Unknown,
        }
    }

    /// `count` commits from `tip` back, after the first `skip`.
    pub fn log(
        &self,
        repo: &Repo,
        tip: &Oid,
        skip: usize,
        count: usize,
        stop: Stop,
    ) -> Result<Listed<Commit>, Trouble> {
        self.there(repo, stop, gitcloud::check_repository)?;
        let done = self.ok(&git::log_args(&repo.top, tip, skip, count), PLAIN, stop)?;
        let items = git::parse_log(&done.out, done.truncated);
        let more = done.truncated || items.len() >= count;
        Ok(Listed { items, more })
    }

    /// The files a commit changed, against its first parent; `None` when
    /// that is not on this computer (the end of a shallow clone).
    pub fn commit_files(
        &self,
        repo: &Repo,
        commit: &Commit,
        stop: Stop,
    ) -> Result<Option<Listed<Change>>, Trouble> {
        if commit.parents.is_empty() {
            let done = self.ok(&git::commit_args(&repo.top, &commit.oid), PLAIN, stop)?;
            if git::has_parent(&done.out) {
                return Ok(None);
            }
        }
        let args = git::changes_args(&repo.top, commit.parents.first(), &commit.oid);
        let done = self.ok(&args, PLAIN, stop)?;
        Ok(Some(Listed {
            items: git::parse_changes(&done.out, done.truncated),
            more: done.truncated,
        }))
    }

    /// The files of a stash, those that were not tracked last.
    pub fn stash_files(
        &self,
        repo: &Repo,
        stash: &Stash,
        stop: Stop,
    ) -> Result<Listed<Change>, Trouble> {
        let args = git::changes_args(&repo.top, Some(&stash.base), &stash.oid);
        let done = self.ok(&args, PLAIN, stop)?;
        let mut items = git::parse_changes(&done.out, done.truncated);
        let mut more = done.truncated;
        if let Some(untracked) = &stash.untracked {
            let done = self.ok(&git::tree_args(&repo.top, untracked), PLAIN, stop)?;
            items.extend(git::parse_tree(&done.out, done.truncated));
            more |= done.truncated;
        }
        Ok(Listed { items, more })
    }

    pub fn branches(&self, repo: &Repo, stop: Stop) -> Result<Listed<Branch>, Trouble> {
        self.there(repo, stop, gitcloud::check_branches)?;
        // one branch to a commit that is gone fails the whole list, or keeps
        // git from ending: then their names alone
        let done = match self.ok(&git::branches_args(&repo.top), PLAIN, stop) {
            Err(Trouble::Failed(_) | Trouble::TimedOut) => {
                self.ok(&git::branch_names_args(&repo.top), PLAIN, stop)?
            }
            done => done?,
        };
        Ok(Listed {
            items: git::parse_branches(&done.out, done.truncated),
            more: done.truncated,
        })
    }

    pub fn stashes(&self, repo: &Repo, stop: Stop) -> Result<Listed<Stash>, Trouble> {
        self.there(repo, stop, gitcloud::check_stashes)?;
        let done = self.ok(&git::stashes_args(&repo.top), PLAIN, stop)?;
        Ok(Listed {
            items: git::parse_stashes(&done.out, done.truncated),
            more: done.truncated,
        })
    }

    /// What git stores as `oid`, a file (not the commit of a submodule).
    pub fn content(&self, repo: &Repo, oid: &Oid, stop: Stop) -> Result<Content, Trouble> {
        let done = (self.run)(&git::blob_args(&repo.top, oid), CONTENT, stop)?;
        if done.truncated {
            return Ok(Content::TooLarge);
        }
        if done.code == Some(0) {
            return Ok(Content::Bytes(done.out));
        }
        let err = String::from_utf8_lossy(&done.err);
        // git's words with and without a remote to ask
        let missing = ["bad file", "could not fetch", "could not get object info"];
        if missing.iter().any(|m| err.contains(m)) {
            return Ok(Content::Unavailable);
        }
        Err(Trouble::Failed(reason(&done)))
    }

    /// In a cloud folder: what `check` asks about is downloaded.
    fn there(
        &self,
        repo: &Repo,
        stop: Stop,
        check: fn(&Path, &Ask, &mut Budget) -> Result<(), Halt>,
    ) -> Result<(), Trouble> {
        if !repo.synced {
            return Ok(());
        }
        self.asked(stop, |ask, b| check(&repo.top, ask, b))
    }

    /// Ask about files, with a new allowance.
    fn asked<T>(
        &self,
        stop: Stop,
        question: impl FnOnce(&Ask, &mut Budget) -> Result<T, Halt>,
    ) -> Result<T, Trouble>
    where
        T: Default,
    {
        let Some(ask) = &self.ask else {
            return Ok(T::default());
        };
        let mut budget = Budget {
            left: gitcloud::MAX_ASKED,
            end: Instant::now() + gitcloud::MAX_TIME,
            clock: &Instant::now,
            stop,
        };
        Ok(question(ask, &mut budget)?)
    }

    /// Run git; anything but success (or an output that was cut) is a
    /// [`Trouble`].
    pub(crate) fn ok(
        &self,
        args: &[OsString],
        limits: Limits,
        stop: Stop,
    ) -> Result<Done, Trouble> {
        let done = (self.run)(args, limits, stop)?;
        if done.code == Some(0) || done.truncated {
            Ok(done)
        } else {
            Err(Trouble::Failed(reason(&done)))
        }
    }
}

/// Repositories to test with, read by the real git without the user's
/// settings.
#[cfg(test)]
pub(crate) mod testrepo {
    use super::*;
    use crate::gitstat::testgit::{alone, git, git_available};

    pub fn reader() -> Reader {
        let run = run_with(alone());
        // time for a busy computer
        let patient: Run = Arc::new(move |args, limits, stop| {
            let time = limits.time.max(Duration::from_secs(60));
            run(args, Limits { time, ..limits }, stop)
        });
        Reader::new(patient, None)
    }

    /// [`reader`] in a synced folder, where `away` is not downloaded.
    pub fn reader_away(away: &'static str) -> Reader {
        let ask = Ask {
            synced: Arc::new(|_| true),
            away: Arc::new(move |p| p.ends_with(away)),
            listed: None,
        };
        Reader::new(run_with(alone()), Some(ask))
    }

    /// [`reader`] with `config` as the user's own settings.
    pub fn reader_with(config: &Path) -> Reader {
        let mut envs = alone();
        envs.retain(|(k, _)| k != "GIT_CONFIG_GLOBAL");
        envs.push(("GIT_CONFIG_GLOBAL".into(), config.into()));
        Reader::new(run_with(envs), None)
    }

    pub fn write(dir: &Path, name: &str, text: &str) {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// A folder for a repository, `None` without a git to test with.
    pub fn repo() -> Option<tempfile::TempDir> {
        if !git_available() {
            eprintln!("no git: not tested");
            return None;
        }
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q", "-b", "main"]);
        Some(tmp)
    }

    pub fn commit_all(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }
}

#[cfg(test)]
mod tests {
    use super::testrepo::{commit_all, repo, write};
    use super::*;
    use crate::git::{Section, Side};
    use crate::gitstat::testgit::{alone, git, git_available};
    use std::sync::Mutex;

    const NEVER: Stop = &|| false;

    /// Opens without anybody's yes.
    struct Wary {
        reader: Reader,
    }

    impl std::ops::Deref for Wary {
        type Target = Reader;
        fn deref(&self) -> &Reader {
            &self.reader
        }
    }

    impl Wary {
        fn new(run: Run, ask: Option<Ask>) -> Wary {
            let reader = Reader::new(run, ask);
            Wary { reader }
        }

        fn open(&self, dir: &Path, stop: Stop) -> Result<Repo, Trouble> {
            self.reader.open(dir, &|_| false, stop)
        }
    }

    fn reader() -> Wary {
        Wary {
            reader: super::testrepo::reader(),
        }
    }

    fn bytes(s: &str) -> Content {
        Content::Bytes(s.as_bytes().to_vec())
    }

    #[test]
    fn a_repository_before_its_first_commit() {
        let Some(tmp) = repo() else { return };
        write(tmp.path(), "a b.txt", "1\n");
        write(tmp.path(), "notes/x", "1\n");
        let r = reader();
        let repo = r.open(tmp.path(), NEVER).unwrap();
        assert_eq!(repo.doing(), None);
        let (st, left_out) = r.status(&repo, NEVER).unwrap();
        assert_eq!(
            (st.head.clone(), st.branch.as_deref(), left_out),
            (None, Some("main"), 0)
        );
        let got: Vec<_> = st
            .items
            .iter()
            .map(|i| (i.section, i.change.path.to_str().unwrap(), i.folder))
            .collect();
        assert_eq!(
            got,
            [
                (Section::Untracked, "a b.txt", false),
                (Section::Untracked, "notes", true),
            ]
        );
        assert!(r.branches(&repo, NEVER).unwrap().items.is_empty());
        assert!(r.stashes(&repo, NEVER).unwrap().items.is_empty());
    }

    #[test]
    fn a_repository_read_from_a_folder_inside_it() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "한글 이름.txt", "one\n");
        write(d, "sub/keep", "k\n");
        commit_all(d, "첫 커밋");
        write(d, "한글 이름.txt", "one\ntwo\n");
        commit_all(d, "second");
        write(d, "한글 이름.txt", "staged\n");
        git(d, &["add", "-A"]);
        write(d, "한글 이름.txt", "changed again\n");
        let r = reader();
        let repo = r.open(&d.join("sub"), NEVER).unwrap();
        assert_eq!(crate::cloud::resolved(&repo.top), crate::cloud::resolved(d));
        let (st, _) = r.status(&repo, NEVER).unwrap();
        let [staged, changed] = &st.items[..] else {
            panic!("{st:?}")
        };
        assert_eq!(
            (staged.section, changed.section),
            (Section::Staged, Section::Changed)
        );
        let content = |s: &Side| match s {
            Side::Blob { oid, .. } => r.content(&repo, oid, NEVER).unwrap(),
            s => panic!("{s:?}"),
        };
        assert_eq!(content(&staged.change.old), bytes("one\ntwo\n"));
        assert_eq!(content(&staged.change.new), bytes("staged\n"));
        assert_eq!(content(&changed.change.old), bytes("staged\n"));
        assert!(matches!(changed.change.new, Side::File { .. }));
        // the history, a page at a time, from a commit that stays the same
        let tip = st.head.unwrap();
        let log = r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).unwrap();
        let subjects: Vec<_> = log.items.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!((subjects, log.more), (vec!["second", "첫 커밋"], false));
        assert_eq!(
            r.log(&repo, &tip, 1, git::LOG_PAGE, NEVER).unwrap().items,
            log.items[1..]
        );
        let files = r
            .commit_files(&repo, &log.items[0], NEVER)
            .unwrap()
            .unwrap()
            .items;
        assert_eq!(files.len(), 1);
        assert_eq!(
            (files[0].path.to_str(), files[0].letter),
            (Some("한글 이름.txt"), 'M')
        );
        // the first commit has no parent: all its files are new
        let files = r
            .commit_files(&repo, &log.items[1], NEVER)
            .unwrap()
            .unwrap()
            .items;
        assert_eq!(files.iter().map(|f| f.letter).collect::<String>(), "AA");
    }

    #[test]
    fn branches_a_merge_with_a_conflict_and_a_detached_head() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "0\n");
        commit_all(d, "base");
        git(d, &["switch", "-q", "-c", "other"]);
        write(d, "f", "theirs\n");
        commit_all(d, "theirs");
        git(d, &["switch", "-q", "main"]);
        write(d, "f", "ours\n");
        commit_all(d, "ours");
        let r = reader();
        let repo = r.open(d, NEVER).unwrap();
        let branches = r.branches(&repo, NEVER).unwrap().items;
        let got: Vec<_> = branches
            .iter()
            .map(|b| (b.name.as_str(), b.current))
            .collect();
        assert_eq!(got, [("main", true), ("other", false)]);
        // (exits with 1: `git` of the tests would not take it)
        let merge = std::process::Command::new("git")
            .envs(alone())
            .arg("-C")
            .arg(d)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(["merge", "-q", "other"])
            .output()
            .unwrap();
        assert!(!merge.status.success());
        assert_eq!(repo.doing(), Some(Doing::Merge));
        let (st, _) = r.status(&repo, NEVER).unwrap();
        assert_eq!(st.items.len(), 1);
        assert_eq!(st.items[0].section, Section::Conflict);
        let Side::Blob { oid, .. } = &st.items[0].change.old else {
            panic!("{st:?}")
        };
        assert_eq!(r.content(&repo, oid, NEVER).unwrap(), bytes("ours\n"));
        git(d, &["merge", "--abort"]);
        git(d, &["switch", "-q", "--detach"]);
        let (st, _) = r.status(&repo, NEVER).unwrap();
        assert!(st.branch.is_none() && st.head.is_some());
    }

    /// git gives up the whole list for it, or (on Windows) does not end.
    #[test]
    fn a_branch_to_a_commit_that_is_gone_does_not_take_the_others_along() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "0\n");
        commit_all(d, "base");
        write(d, ".git/refs/heads/gone", &format!("{}\n", "a".repeat(40)));
        let run = run_with(alone());
        let brief: Run = Arc::new(move |args, limits, stop| {
            // the first form of the list alone may not end
            let first = args.iter().any(|a| a.to_string_lossy().contains("subject"));
            let time = Duration::from_secs(if first { 3 } else { 40 });
            run(args, Limits { time, ..limits }, stop)
        });
        let r = Wary::new(brief, None);
        let repo = r.open(d, NEVER).unwrap();
        let branches = r.branches(&repo, NEVER).unwrap().items;
        let got: Vec<_> = branches
            .iter()
            .map(|b| (b.name.as_str(), b.current))
            .collect();
        assert_eq!(got, [("gone", false), ("main", true)]);
    }

    #[test]
    fn what_was_committed_is_shown_and_not_a_replacement() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        for n in ["1", "2", "3"] {
            write(d, "f", &format!("{n}\n"));
            commit_all(d, n);
        }
        let r = reader();
        let repo = r.open(d, NEVER).unwrap();
        let tip = r.status(&repo, NEVER).unwrap().0.head.unwrap();
        let before = r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).unwrap();
        let files = |c| r.commit_files(&repo, c, NEVER).unwrap().unwrap().items;
        let last = files(&before.items[0]);
        let Side::Blob { oid, .. } = &last[0].new else {
            panic!("{last:?}")
        };
        let old = before.items[2].oid.as_str();
        let first = files(&before.items[2]);
        let Side::Blob { oid: other, .. } = &first[0].new else {
            panic!("{first:?}")
        };
        git(d, &["replace", oid.as_str(), other.as_str()]);
        git(d, &["replace", before.items[1].oid.as_str(), old]);
        assert_eq!(r.content(&repo, oid, NEVER).unwrap(), bytes("3\n"));
        assert_eq!(r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).unwrap(), before);
        assert_eq!(files(&before.items[0]), last);
        // the older way to say that a commit has other parents
        git(d, &["replace", "-d", before.items[1].oid.as_str()]);
        let graft = format!("{} {old}\n", tip.as_str());
        write(d, ".git/info/grafts", &graft);
        assert_eq!(r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).unwrap(), before);
    }

    #[test]
    fn the_oldest_commit_of_a_shallow_clone_does_not_look_like_the_first() {
        let Some(tmp) = repo() else { return };
        let (d, other) = (tmp.path(), tempfile::tempdir().unwrap());
        write(d, "f", "1\n");
        commit_all(d, "one");
        write(d, "g", "1\n");
        commit_all(d, "two");
        let r = reader();
        let slashes = d.to_str().unwrap().replace('\\', "/");
        let from = format!("file:///{}", slashes.trim_start_matches('/'));
        let copy = other.path().join("copy");
        let to = copy.to_str().unwrap();
        git(other.path(), &["clone", "-q", "--depth=1", &from, to]);
        for (at, known) in [(&copy, false), (&d.to_path_buf(), true)] {
            let repo = r.open(at, NEVER).unwrap();
            let tip = r.status(&repo, NEVER).unwrap().0.head.unwrap();
            let log = r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).unwrap().items;
            assert_eq!(log.len(), if known { 2 } else { 1 });
            let oldest = log.last().unwrap();
            assert!(oldest.parents.is_empty());
            let files = r.commit_files(&repo, oldest, NEVER).unwrap();
            assert_eq!(files.map(|f| f.items.len()), known.then_some(1));
        }
    }

    #[test]
    fn a_repository_with_the_longer_hashes() {
        if !git_available() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main", "--object-format=sha256"]);
        write(d, "f", "1\n");
        commit_all(d, "one");
        write(d, "f", "2\n");
        let r = reader();
        let repo = r.open(d, NEVER).unwrap();
        let (st, _) = r.status(&repo, NEVER).unwrap();
        let tip = st.head.unwrap();
        assert_eq!(tip.as_str().len(), 64);
        let Side::Blob { oid, .. } = &st.items[0].change.old else {
            panic!("{:?}", st.items)
        };
        assert_eq!(r.content(&repo, oid, NEVER).unwrap(), bytes("1\n"));
        let log = r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).unwrap().items;
        let files = r.commit_files(&repo, &log[0], NEVER).unwrap().unwrap();
        assert_eq!(files.items.len(), 1);
        assert_eq!(r.branches(&repo, NEVER).unwrap().items[0].oid, tip);
    }

    /// git goes through such a link, to a place nobody asked about.
    #[cfg(unix)]
    #[test]
    fn a_link_among_the_refs_is_not_followed() {
        let tmp = git_folder();
        let heads = tmp.path().join(".git/refs/heads");
        std::fs::create_dir_all(&heads).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        write(elsewhere.path(), "b", "");
        std::os::unix::fs::symlink(elsewhere.path(), heads.join("link")).unwrap();
        let (r, calls) = cloudy(&[], TRACKED);
        let repo = r.open(tmp.path(), NEVER).unwrap();
        let before = calls.lock().unwrap().len();
        let got = r.branches(&repo, NEVER).unwrap_err();
        assert_eq!(got, Trouble::Cloud(Halt::Unknown));
        assert_eq!(calls.lock().unwrap().len(), before);
    }

    #[test]
    fn a_stash_with_its_untracked_files() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "0\n");
        commit_all(d, "base");
        write(d, "f", "1\n");
        write(d, "new", "n\n");
        git(d, &["stash", "push", "-q", "-u", "-m", "메시지"]);
        let r = reader();
        let repo = r.open(d, NEVER).unwrap();
        let stashes = r.stashes(&repo, NEVER).unwrap().items;
        assert_eq!(stashes.len(), 1);
        assert_eq!(
            (stashes[0].place.as_str(), stashes[0].message.as_str()),
            ("stash@{0}", "On main: 메시지")
        );
        let files = r.stash_files(&repo, &stashes[0], NEVER).unwrap().items;
        let got: Vec<_> = files
            .iter()
            .map(|f| (f.letter, f.path.to_str().unwrap()))
            .collect();
        assert_eq!(got, [('M', "f"), ('A', "new")]);
    }

    #[test]
    fn a_linked_work_tree_and_a_staged_submodule() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "0\n");
        commit_all(d, "base");
        let other = tempfile::tempdir().unwrap();
        let (tree, lib) = (other.path().join("tree"), other.path().join("lib"));
        git(d, &["worktree", "add", "-q", tree.to_str().unwrap()]);
        let r = reader();
        let repo = r.open(&tree, NEVER).unwrap();
        assert_eq!(
            r.status(&repo, NEVER).unwrap().0.branch.as_deref(),
            Some("tree")
        );
        let branches = r.branches(&repo, NEVER).unwrap().items;
        assert!(branches.iter().all(|b| b.in_worktree));
        std::fs::create_dir(&lib).unwrap();
        git(&lib, &["init", "-q", "-b", "main"]);
        write(&lib, "l", "0\n");
        commit_all(&lib, "lib");
        let from = lib.to_str().unwrap();
        git(
            d,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "--quiet",
                "add",
                from,
                "lib",
            ],
        );
        commit_all(d, "with lib");
        write(&d.join("lib"), "l", "1\n");
        commit_all(&d.join("lib"), "later");
        git(d, &["add", "lib"]);
        let repo = r.open(d, NEVER).unwrap();
        let (st, _) = r.status(&repo, NEVER).unwrap();
        let [item] = &st.items[..] else {
            panic!("{st:?}")
        };
        assert_eq!(item.section, Section::Staged);
        assert!(item.change.is_submodule());
        // though the repository asks for silence about it
        git(
            d,
            &["config", "-f", ".gitmodules", "submodule.lib.ignore", "all"],
        );
        git(d, &["add", ".gitmodules"]);
        git(d, &["commit", "-q", "-m", "later lib"]);
        let head = r.status(&repo, NEVER).unwrap().0.head.unwrap();
        let log = r.log(&repo, &head, 0, git::LOG_PAGE, NEVER).unwrap().items;
        let files = r
            .commit_files(&repo, &log[0], NEVER)
            .unwrap()
            .unwrap()
            .items;
        let paths: Vec<_> = files.iter().map(|f| f.path.to_str().unwrap()).collect();
        assert_eq!(paths, [".gitmodules", "lib"]);
    }

    #[test]
    fn why_a_folder_cannot_be_shown() {
        let Some(tmp) = repo() else { return };
        let r = reader();
        let none = tempfile::tempdir().unwrap();
        assert_eq!(r.open(none.path(), NEVER), Err(Trouble::NotRepo));
        let own = tmp.path().join(".git");
        assert_eq!(r.open(&own, NEVER), Err(Trouble::NoWorkTree));
        git(none.path(), &["init", "-q", "--bare", "bare.git"]);
        assert_eq!(
            r.open(&none.path().join("bare.git"), NEVER),
            Err(Trouble::NoWorkTree)
        );
        git(tmp.path(), &["config", "core.sshCommand", "secret-value"]);
        let refused = r.open(tmp.path(), NEVER).unwrap_err();
        let Trouble::Settings(Refused { keys, ask, .. }) = &refused else {
            panic!("{refused:?}")
        };
        assert_eq!(*keys, ["core.sshcommand"]);
        assert!(ask.is_some());
        assert!(!refused.text().contains("secret"), "{}", refused.text());
        assert_eq!(r.open(tmp.path(), &|| true), Err(Trouble::Stopped));
        let gone: Run = Arc::new(|_, _, _| Err(RunError::Missing));
        assert_eq!(
            Wary::new(gone, None).open(tmp.path(), NEVER),
            Err(Trouble::NoGit)
        );
        let failed = |err: &str| {
            let err = err.as_bytes().to_vec();
            let run: Run = Arc::new(move |_, _, _| {
                Ok(Done {
                    code: Some(128),
                    err: err.clone(),
                    ..Done::default()
                })
            });
            Wary::new(run, None).open(tmp.path(), NEVER).unwrap_err()
        };
        assert_eq!(
            failed("fatal: detected dubious ownership in repository at '/x'\n"),
            Trouble::Owner
        );
        assert_eq!(
            failed("warning: x\nfatal: bad \x1b[31mthing\n"),
            Trouble::Failed("bad ?[31mthing".into())
        );
        assert!(matches!(failed(""), Trouble::Failed(_)));
    }

    #[test]
    fn a_repository_the_user_said_yes_to_opens_until_its_settings_change() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "1\n");
        commit_all(d, "one");
        // (a filter of its own is switched off all the same)
        git(d, &["config", "filter.k.clean", "exit 1"]);
        git(d, &["config", "filter.k.required", "true"]);
        git(d, &["config", "http.https://me:secret@host/.proxy", "p"]);
        write(d, ".gitattributes", "* filter=k\n");
        write(d, "f", "2\n");
        let r = reader();
        let asked = |trusted: &dyn Fn(&Seal) -> bool| match r.reader.open(d, trusted, NEVER) {
            Err(Trouble::Settings(Refused { keys, ask, .. })) => (keys, ask.unwrap().1),
            other => panic!("{other:?}"),
        };
        let (keys, seal) = asked(&|_| false);
        let names = [
            "filter.k.clean",
            "filter.k.required",
            "http.https://…@host/.proxy",
        ];
        assert_eq!(keys, names);
        let yes = |s: &Seal| *s == seal;
        let repo = r.reader.open(d, &yes, NEVER).unwrap();
        let (st, _) = r.status(&repo, NEVER).unwrap();
        assert_eq!(st.items.len(), 2, "{st:?}");
        // an ordinary setting more is fine, another value is not
        git(d, &["config", "user.name", "x"]);
        assert!(r.reader.open(d, &yes, NEVER).is_ok());
        git(d, &["config", "filter.k.clean", "exit 2"]);
        assert_ne!(asked(&yes).1, seal);
    }

    #[test]
    fn settings_that_name_another_work_tree_do_not_open() {
        let Some(tmp) = repo() else { return };
        let home = tmp.path();
        // the folder above is a repository too
        let d = home.join("inner");
        std::fs::create_dir(&d).unwrap();
        git(&d, &["init", "-q", "-b", "main"]);
        let r = reader();
        assert!(r.reader.open(&d, &|_| true, NEVER).is_ok());
        git(&d, &["config", "core.worktree", "../.."]);
        let got = r.reader.open(&d, &|_| true, NEVER);
        let Err(Trouble::Elsewhere(top)) = got else {
            panic!("{got:?}")
        };
        assert_eq!(crate::cloud::resolved(&top), crate::cloud::resolved(home));
        // a submodule names its own folder that way
        git(&d, &["config", "core.worktree", ".."]);
        assert!(r.reader.open(&d, &|_| true, NEVER).is_ok());
    }

    #[test]
    fn no_login_is_in_the_names_shown() {
        let name = |key: &str| {
            let setting = gitstat::Setting {
                scope: b"local".to_vec(),
                key: key.into(),
                value: None,
            };
            shown_keys(&[setting]).remove(0)
        };
        for (key, want) in [
            ("http.https://me:pw@h/.proxy", "http.https://…@h/.proxy"),
            ("http.me:pw@host.extraheader", "http.…@host.extraheader"),
            ("credential.user:pw@host.helper", "credential.…@host.helper"),
            ("http.me:a://b@host.proxy", "http.…@host.proxy"),
            ("http.https://me:a://b@h.proxy", "http.https://…@h.proxy"),
            ("http.https://me:a@b@h.proxy", "http.https://…@h.proxy"),
            ("core.sshcommand", "core.sshcommand"),
            ("http.https://h/.proxy", "http.https://h/.proxy"),
        ] {
            assert_eq!(name(key), want);
        }
    }

    #[test]
    fn settings_that_are_cut_say_so() {
        let refused = |keys: &[&str]| Refused {
            keys: keys.iter().map(|k| k.to_string()).collect(),
            ask: None,
            top: PathBuf::new(),
            cut: true,
        };
        let some = Trouble::Settings(refused(&["odd.key"])).text();
        assert!(
            some.contains("odd.key") && some.contains("더 있음"),
            "{some}"
        );
        let text = Trouble::Settings(refused(&[])).text();
        assert!(!text.ends_with(": ") && text.contains("많"), "{text}");
    }

    /// The commands run at the top: what git finds there has to be what the
    /// yes was for.
    #[test]
    fn a_yes_does_not_open_the_repository_around() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "1\n");
        write(d, ".gitattributes", "* filter=evil\n");
        commit_all(d, "one");
        git(d, &["config", "filter.evil.clean", "echo ran"]);
        // git's files right in a folder, which says that it is above
        let x = d.join("x");
        git(d, &["init", "-q", "--bare", "-b", "main", "x"]);
        git(&x, &["config", "core.bare", "false"]);
        git(&x, &["config", "core.worktree", ".."]);
        let r = reader();
        let got = r.reader.open(&x, &|_| true, NEVER);
        assert!(matches!(got, Err(Trouble::Elsewhere(_))), "{got:?}");
    }

    /// The settings can depend on the way git came to the repository.
    #[cfg(unix)]
    #[test]
    fn the_settings_are_those_of_the_place_the_commands_run_at() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "f", "1\n");
        commit_all(d, "one");
        std::fs::rename(d.join(".git"), d.join("real.git")).unwrap();
        std::os::unix::fs::symlink("real.git", d.join(".git")).unwrap();
        write(
            d,
            "real.git/more",
            "[filter \"evil\"]\n\tclean = echo ran\n",
        );
        git(d, &["config", "core.worktree", ".."]);
        git(d, &["config", "includeIf.gitdir:**/.git.path", "more"]);
        let got = reader().reader.open(&d.join("real.git"), &|_| false, NEVER);
        let Err(Trouble::Settings(refused)) = got else {
            panic!("{got:?}")
        };
        let named = |k: &str| refused.keys.iter().any(|n| n == k);
        assert!(named("filter.evil.clean"), "{refused:?}");
        let repo = reader()
            .reader
            .open(&d.join("real.git"), &|_| true, NEVER)
            .unwrap();
        assert_eq!(repo.filters, ["evil"]);
    }

    #[test]
    fn a_folder_that_only_looks_like_a_repository_is_passed_over() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        write(d, "sub/.git/HEAD", "ref: refs/heads/main\n");
        let r = reader();
        let repo = r.open(&d.join("sub"), NEVER).unwrap();
        assert_eq!(crate::cloud::resolved(&repo.top), crate::cloud::resolved(d));
    }

    #[test]
    fn a_filter_that_cannot_be_switched_off_is_not_opened_with_a_yes() {
        use std::io::Write;
        let Some(tmp) = repo() else { return };
        let config = tmp.path().join(".git/config");
        let mut file = std::fs::File::options().append(true).open(config).unwrap();
        file.write_all(b"[filter \"\xff\"]\n\tclean = echo ran\n")
            .unwrap();
        let got = reader().reader.open(tmp.path(), &|_| true, NEVER);
        let Err(Trouble::Settings(refused)) = got else {
            panic!("{got:?}")
        };
        assert_eq!(refused.ask, None);
    }

    /// A fake git, the commands it was given, and files that are away.
    fn cloudy(
        away: &'static [&'static str],
        tracked: &'static str,
    ) -> (Wary, Arc<Mutex<Vec<String>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&calls);
        let run: Run = Arc::new(move |args, _, _| {
            let a: Vec<_> = args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let dir = &a[a.iter().position(|a| a == "-C").unwrap() + 1];
            let is = |name: &str| a.iter().any(|a| a == name);
            log.lock().unwrap().push(a.join(" "));
            let out = if is("rev-parse") {
                format!("true\n{dir}\n{dir}/.git\n")
            } else if is("ls-files") {
                tracked.to_string()
            } else {
                String::new()
            };
            let code = Some(i32::from(is("--get-regexp")));
            Ok(Done {
                code,
                out: out.into_bytes(),
                ..Done::default()
            })
        });
        let ask = Ask {
            synced: Arc::new(|_| true),
            away: Arc::new(move |p| away.iter().any(|a| p.ends_with(a))),
            listed: None,
        };
        (Wary::new(run, Some(ask)), calls)
    }

    fn git_folder() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), ".git/HEAD", "ref: refs/heads/main\n");
        write(tmp.path(), ".git/refs/tags/deep/v1", "");
        write(tmp.path(), ".git/logs/refs/stash", "");
        tmp
    }

    const TRACKED: &str = "100644 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0\tgone.txt\0\
                           160000 aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa 0\tlib\0";

    #[test]
    fn files_that_are_away_are_left_out_of_the_status() {
        let tmp = git_folder();
        let (r, calls) = cloudy(&["gone.txt"], TRACKED);
        let repo = r.open(tmp.path(), NEVER).unwrap();
        assert_eq!(r.status(&repo, NEVER).unwrap().1, 1);
        let calls = calls.lock().unwrap();
        assert!(
            calls
                .last()
                .unwrap()
                .ends_with("-- . :(exclude,literal)gone.txt")
        );
    }

    #[test]
    fn git_is_not_run_when_a_file_of_its_own_is_away() {
        let tmp = git_folder();
        let away = Err(Trouble::Cloud(Halt::NotDownloaded));
        write(tmp.path(), ".git/objects/info/commit-graphs/graph-1", "");
        for file in [
            &[".git/index"],
            &[".git/shallow"],
            &["commit-graphs/graph-1"],
        ] {
            let (r, calls) = cloudy(file, TRACKED);
            assert_eq!(r.open(tmp.path(), NEVER), away, "{file:?}");
            assert!(calls.lock().unwrap().is_empty());
        }
        // the commit a submodule is at
        write(tmp.path(), "lib/.git/HEAD", "ref: refs/heads/main\n");
        let (r, calls) = cloudy(&["lib/.git/HEAD"], TRACKED);
        let repo = r.open(tmp.path(), NEVER).unwrap();
        assert_eq!(
            r.status(&repo, NEVER).unwrap_err(),
            Trouble::Cloud(Halt::NotDownloaded)
        );
        assert!(!calls.lock().unwrap().iter().any(|c| c.contains(" status ")));
    }

    #[test]
    fn the_lists_ask_about_the_refs_they_read() {
        let tmp = git_folder();
        let tip = Oid::parse("a".repeat(40).as_bytes()).unwrap();
        write(tmp.path(), ".git/worktrees/w/HEAD", "ref: refs/heads/w\n");
        write(tmp.path(), ".git/worktrees/w/gitdir", "/w/.git\n");
        write(tmp.path(), ".git/refs/heads/deep/b", "");
        write(tmp.path(), ".git/refs/remotes/o/m", "");
        // who reads the file: the list of branches, the stashes
        for (file, branches, stashes) in [
            (&["heads/deep/b"], true, false),
            (&["remotes/o/m"], true, false),
            (&["worktrees/w/HEAD"], true, false),
            (&["worktrees/w/gitdir"], true, false),
            (&["logs/refs/stash"], false, true),
            (&["refs/stash"], false, true),
            // (there may be thousands)
            (&["deep/v1"], false, false),
        ] {
            let (r, calls) = cloudy(file, TRACKED);
            let repo = r.open(tmp.path(), NEVER).unwrap();
            let before = calls.lock().unwrap().len();
            let away = Some(Trouble::Cloud(Halt::NotDownloaded));
            let got = r.branches(&repo, NEVER).err();
            assert_eq!(got, away.clone().filter(|_| branches), "{file:?}");
            let got = r.stashes(&repo, NEVER).err();
            assert_eq!(got, away.filter(|_| stashes), "{file:?}");
            let ran = calls.lock().unwrap().len() - before;
            assert_eq!(ran, usize::from(!branches) + usize::from(!stashes));
            // the history starts at a hash
            assert!(
                r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).is_ok(),
                "{file:?}"
            );
        }
        // from a linked work tree: what the main one has checked out
        let own = tmp.path().join(".git/worktrees/w");
        write(&own, "commondir", "../..\n");
        let linked = tempfile::tempdir().unwrap();
        write(
            linked.path(),
            ".git",
            &format!("gitdir: {}\n", own.display()),
        );
        for file in [&[".git/HEAD"], &[".git/config.worktree"]] {
            let (r, _) = cloudy(file, TRACKED);
            let repo = r.open(linked.path(), NEVER).unwrap();
            let got = r.branches(&repo, NEVER).unwrap_err();
            assert_eq!(got, Trouble::Cloud(Halt::NotDownloaded));
        }
    }

    #[test]
    fn a_content_that_is_too_large_or_not_here() {
        let one = |done: Done| {
            let run: Run = Arc::new(move |_, _, _| Ok(done.clone()));
            let repo = Repo {
                top: "/r".into(),
                own: "/r/.git".into(),
                filters: Vec::new(),
                synced: false,
            };
            let oid = Oid::parse("a".repeat(40).as_bytes()).unwrap();
            Reader::new(run, None).content(&repo, &oid, NEVER)
        };
        let cut = Done {
            truncated: true,
            ..Done::default()
        };
        assert_eq!(one(cut), Ok(Content::TooLarge));
        // the list of branches is not read twice for want of its end
        let calls = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&calls);
        let run: Run = Arc::new(move |_, _, _| {
            *counted.lock().unwrap() += 1;
            Err(RunError::NoEnd)
        });
        let repo = Repo {
            top: "/r".into(),
            own: "/r/.git".into(),
            filters: Vec::new(),
            synced: false,
        };
        let got = Reader::new(run, None).branches(&repo, NEVER);
        assert_eq!((got, *calls.lock().unwrap()), (Err(Trouble::NoEnd), 1));
        let failed = |err: &str| Done {
            code: Some(128),
            err: err.into(),
            ..Done::default()
        };
        assert_eq!(
            one(failed("fatal: git cat-file aaa: bad file\n")),
            Ok(Content::Unavailable)
        );
        assert!(matches!(
            one(failed("fatal: other\n")),
            Err(Trouble::Failed(_))
        ));
    }

    // ---- programs that a repository names ----

    /// A program that leaves its name in `ran`, and then does `more`.
    #[cfg(unix)]
    fn bait(dir: &Path, name: &str, more: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let ran = dir.join("ran");
        std::fs::write(
            &path,
            format!("#!/bin/sh\necho {name} >> '{}'\n{more}\n", ran.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
        path.to_str().unwrap().to_string()
    }

    /// The baits taken since the last question.
    #[cfg(unix)]
    fn taken(dir: &Path) -> Vec<String> {
        let ran = dir.join("ran");
        let text = std::fs::read_to_string(&ran).unwrap_or_default();
        let _ = std::fs::remove_file(ran);
        let mut names: Vec<String> = text.lines().map(str::to_string).collect();
        names.sort();
        names.dedup();
        names
    }

    /// git as anyone would run it, whatever it says.
    #[cfg(unix)]
    fn plain(dir: &Path, args: &[&str]) {
        let _ = std::process::Command::new("git")
            .envs(alone())
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
    }

    /// [`Reader::open`] refuses such repositories; the commands themselves
    /// must hold too. (All but one thing: a filter is switched off by its
    /// name, so one that is added after the repository was opened is not. It
    /// is opened anew for each reload.)
    #[cfg(unix)]
    #[test]
    fn no_command_of_the_pane_runs_a_program_of_the_repository() {
        let Some(tmp) = repo() else { return };
        let (d, traps) = (tmp.path(), tempfile::tempdir().unwrap());
        let traps = traps.path();
        let none: Vec<String> = Vec::new();
        write(d, "f", "1\n");
        commit_all(d, "one");
        // (a commit with a signature that nobody made)
        let text = std::process::Command::new("git")
            .envs(alone())
            .arg("-C")
            .arg(d)
            .args(["cat-file", "commit", "HEAD"])
            .output()
            .unwrap()
            .stdout;
        let text = String::from_utf8(text).unwrap();
        let signed = text.replacen(
            "\n\n",
            "\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n\n",
            1,
        );
        write(traps, "commit", &signed);
        let file = traps.join("commit");
        let made = std::process::Command::new("git")
            .envs(alone())
            .arg("-C")
            .arg(d)
            .args(["hash-object", "-t", "commit", "-w", file.to_str().unwrap()])
            .output()
            .unwrap();
        let oid = String::from_utf8(made.stdout).unwrap().trim().to_string();
        git(d, &["update-ref", "refs/heads/main", &oid]);
        git(
            d,
            &[
                "update-ref",
                "--create-reflog",
                "-m",
                "s",
                "refs/stash",
                &oid,
            ],
        );
        let repo = Repo {
            top: d.to_path_buf(),
            own: d.join(".git"),
            filters: vec!["k".into()],
            synced: false,
        };
        let r = reader();
        let tip = Oid::parse(oid.as_bytes()).unwrap();

        git(d, &["config", "log.showSignature", "true"]);
        git(d, &["config", "gpg.program", &bait(traps, "gpg", "exit 1")]);
        plain(d, &["log", "-1"]);
        assert_eq!(taken(traps), ["gpg"], "the control");
        plain(d, &["stash", "list"]);
        assert_eq!(taken(traps), ["gpg"], "the control");
        let log = r.log(&repo, &tip, 0, git::LOG_PAGE, NEVER).unwrap();
        r.stashes(&repo, NEVER).unwrap();
        r.branches(&repo, NEVER).unwrap();
        r.commit_files(&repo, &log.items[0], NEVER).unwrap();
        assert_eq!(taken(traps), none);

        git(
            d,
            &[
                "config",
                "core.fsmonitor",
                &bait(traps, "monitor", "exit 1"),
            ],
        );
        git(
            d,
            &["config", "filter.k.clean", &bait(traps, "clean", "cat")],
        );
        write(d, ".git/info/attributes", "* filter=k diff=k\n");
        git(d, &["config", "diff.external", &bait(traps, "ext", "")]);
        git(d, &["config", "diff.k.textconv", &bait(traps, "conv", "")]);
        // the same size, so that git has to read it
        write(d, "f", "2\n");
        let old = std::time::SystemTime::now() - Duration::from_secs(86_400);
        let f = std::fs::File::options()
            .write(true)
            .open(d.join("f"))
            .unwrap();
        f.set_modified(old).unwrap();
        plain(d, &["--no-optional-locks", "status"]);
        assert_eq!(taken(traps), ["clean", "monitor"], "the control");
        let (st, _) = r.status(&repo, NEVER).unwrap();
        assert_eq!(st.items.len(), 1);
        let Side::Blob { oid, .. } = &st.items[0].change.old else {
            panic!("{st:?}")
        };
        assert_eq!(r.content(&repo, oid, NEVER).unwrap(), bytes("1\n"));
        assert_eq!(taken(traps), none);
    }

    /// A content that only the remote has is not fetched.
    #[cfg(unix)]
    #[test]
    fn a_missing_content_is_told_and_the_remote_is_not_asked() {
        let Some(tmp) = repo() else { return };
        let (d, other) = (tmp.path(), tempfile::tempdir().unwrap());
        let traps = other.path();
        write(d, "f", "1\n");
        commit_all(d, "one");
        write(d, "f", "2\n");
        commit_all(d, "two");
        git(d, &["config", "uploadpack.allowFilter", "true"]);
        let copy = traps.join("copy");
        let from = format!("file://{}", d.display());
        git(
            traps,
            &[
                "clone",
                "-q",
                "--filter=blob:none",
                &from,
                copy.to_str().unwrap(),
            ],
        );
        git(
            &copy,
            &[
                "config",
                "remote.origin.uploadpack",
                &bait(traps, "upload", "exit 1"),
            ],
        );
        // (wins over the `protocol.allow=never` of the command)
        git(&copy, &["config", "protocol.file.allow", "always"]);
        let repo = Repo {
            top: copy.clone(),
            own: copy.join(".git"),
            filters: Vec::new(),
            synced: false,
        };
        let r = reader();
        let head = r.status(&repo, NEVER).unwrap().0.head.unwrap();
        let log = r.log(&repo, &head, 0, git::LOG_PAGE, NEVER).unwrap().items;
        let files = r
            .commit_files(&repo, &log[0], NEVER)
            .unwrap()
            .unwrap()
            .items;
        let Side::Blob { oid, .. } = &files[0].old else {
            panic!("{files:?}")
        };
        assert!(taken(traps).is_empty());
        plain(&copy, &["cat-file", "blob", oid.as_str()]);
        assert_eq!(taken(traps), ["upload"], "the control");
        assert_eq!(r.content(&repo, oid, NEVER).unwrap(), Content::Unavailable);
        assert!(taken(traps).is_empty());
    }
}
