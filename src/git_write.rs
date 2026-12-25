//! Before hdir changes a repository (HDIR-329, `docs/git.md` §5): what git
//! would run of it then. A write goes as in a shell, with hooks and filters,
//! so the user is told of them and asked once. That yes is not the one for
//! looking ([`crate::git_trust::Kind`]).
//!
//! Two things are not in it, and are up to the commands: a submodule has
//! settings of its own, which `add` of the submodule, `stash` and `switch`
//! heed; and hooks that lie in the work tree, or that a link leads to there,
//! are others after a `switch` ([`crate::git_switch`]).
//!
//! The writing itself is in [`crate::git_do`].

use std::io::Read;
use std::path::{Path, PathBuf};

use crate::checksum::Sha256;
use crate::cloud::{self, Asks};
use crate::git_run::{PLAIN, Reader, Repo, Stop, Trouble, shown_key};
use crate::git_trust::Seal;
use crate::gitcloud::Halt;
use crate::gitstat::{self, Setting};
use crate::i18n::t;
use crate::platform::os_from_bytes;

/// The most that is read of all hooks together.
const MOST_OF_HOOKS: u64 = 16 * 1024 * 1024;

/// What the user has to say yes to before the repository is written to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consent {
    /// git's folder, and what the yes is for.
    pub own: PathBuf,
    pub seal: Seal,
    /// Where the hooks are, and their names.
    pub hooks_at: PathBuf,
    pub hooks: Vec<String>,
    /// The settings of the repository that hdir does not know, to show: the
    /// name, and of a known kind of command what it starts (see [`told`]).
    /// Nothing else of a value, it may be a secret.
    pub settings: Vec<String>,
    /// The commit that may bring other hooks: the yes is for once.
    pub with: Option<With>,
}

/// A commit whose files come into the work tree, maybe hooks among them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct With {
    /// In short.
    pub commit: String,
    /// The files that it has in the folder of the hooks. `None`: not known.
    pub hooks: Option<Vec<String>>,
}

/// The command lines of the settings, the user's own too, as they were
/// before git ran: what it runs may change them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commands {
    /// Longest first.
    lines: Vec<String>,
    top: PathBuf,
    /// The proxies with their logins and the push options, and what to show
    /// for them. Only git with a remote says them, so they are not in
    /// [`hidden_in`](Self::hidden_in).
    pub(crate) secrets: Vec<(String, String)>,
    /// No hook, filter or other command runs, as far as can be told: what is
    /// written then is git's own.
    pub only_git: bool,
    /// The folder of the hooks, also when they are the user's own.
    pub hooks_at: PathBuf,
    /// A setting of the repository says where they are.
    pub hooks_named: bool,
}

/// Where a path leads, for the hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// Through the work tree, or to a file of it: a commit can have that.
    /// Also when it cannot be told.
    Tree,
    Elsewhere,
    /// git, in its own process, would come to another place.
    Odd,
}

/// Links are followed by hand, one to nothing too: a switch may put
/// something there. git's own `.git` at the top is not of the work tree.
/// Blocking.
pub fn way(path: &Path, top: &Path) -> Way {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let Ok(top) = top.canonicalize() else {
        return Way::Tree;
    };
    // (a commit may have this; the top itself is on the way to `.git` too)
    let below = |at: &Path| {
        let first = at.strip_prefix(&top).map(|rel| rel.components().next());
        matches!(first, Ok(Some(part)) if part.as_os_str() != ".git")
    };
    let mut rest: Vec<PathBuf> = Vec::new();
    let ahead = |rest: &mut Vec<PathBuf>, path: &Path| {
        rest.extend(
            path.components()
                .rev()
                .map(|c| PathBuf::from(c.as_os_str())),
        );
    };
    ahead(&mut rest, path);
    let (mut at, mut links) = (PathBuf::new(), 0);
    while let Some(part) = rest.pop() {
        if part.as_os_str() == ".." {
            // (Windows takes these out before it follows a link)
            if cfg!(windows) {
                return Way::Tree;
            }
            at.pop();
        } else {
            at.push(&part);
        }
        // (`C:` alone is the folder one is in there, not a place)
        if !at.has_root() {
            continue;
        }
        // `/proc/self` is another one for each process
        if cfg!(unix) && at.starts_with("/proc") {
            return Way::Odd;
        }
        match at.symlink_metadata() {
            Ok(meta) if meta.is_symlink() => {
                // (the link itself is a file that git may write)
                if below(&at) {
                    return Way::Tree;
                }
                links += 1;
                let Some(to) = std::fs::read_link(&at).ok().filter(|_| links <= 40) else {
                    return Way::Tree;
                };
                // (this computer has a name there too)
                if on_another_server(&to, &top) {
                    return Way::Tree;
                }
                at.pop();
                ahead(&mut rest, &to);
                continue;
            }
            // (one name for it: git knows the short ones of Windows, and
            // other cases)
            Ok(_) => match at.canonicalize() {
                Ok(real) if same_place(&real, &top) => at.clone_from(&top),
                Ok(real) => at = real,
                Err(_) => return Way::Tree,
            },
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => {}
            Err(_) => return Way::Tree,
        }
        if below(&at) {
            return Way::Tree;
        }
    }
    match at == top || !at.has_root() {
        true => Way::Tree,
        false => Way::Elsewhere,
    }
}

/// Are these one folder? (On Linux a disk that does not tell cases apart
/// takes a name as it is typed.)
#[cfg(unix)]
fn same_place(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let id = |p: &Path| p.metadata().map(|m| (m.dev(), m.ino())).ok();
    a == b || id(a).is_some_and(|a| Some(a) == id(b))
}

#[cfg(not(unix))]
fn same_place(a: &Path, b: &Path) -> bool {
    a == b
}

/// What git would run of the repository itself in a write (`None`: nothing),
/// and every command that the settings name. The user's own settings are not
/// asked about. Blocking.
pub fn judge(
    reader: &Reader,
    repo: &Repo,
    stop: Stop,
) -> Result<(Option<Consent>, Commands), Trouble> {
    judge_it(reader, repo, true, stop)
}

/// The same for a git that runs with the hooks off.
pub fn judge_without_hooks(
    reader: &Reader,
    repo: &Repo,
    stop: Stop,
) -> Result<(Option<Consent>, Commands), Trouble> {
    judge_it(reader, repo, false, stop)
}

fn judge_it(
    reader: &Reader,
    repo: &Repo,
    with_hooks: bool,
    stop: Stop,
) -> Result<(Option<Consent>, Commands), Trouble> {
    // (never the arguments of a read: they switch the hooks off)
    let settings = reader.ok(&gitstat::settings_args(&repo.top), PLAIN, stop)?;
    if settings.truncated {
        return Err(unsure(t(
            "저장소의 설정이 너무 많음",
            "the repository has too many settings",
        )));
    }
    let all = gitstat::settings(&settings.out);
    let mut commands = commands(&all, &repo.top);
    let mut settings = gitstat::refused_settings(&settings.out);
    // a known one, but to sign its file is opened
    settings.extend(
        all.iter()
            .filter(|s| key_on_a_server(s, &repo.top))
            .cloned(),
    );
    let at = reader.ok(&gitstat::hooks_args(&repo.top), PLAIN, stop)?;
    let set = all
        .iter()
        .rfind(|s| s.key.eq_ignore_ascii_case(b"core.hookspath"));
    let at = hooks_folder(&repo.top, &at.out, set)?;
    commands.hooks_at.clone_from(&at);
    commands.hooks_named = set.is_some_and(is_the_repositorys);
    let hooks = if !with_hooks || set.is_some_and(|set| is_the_users(set, &repo.top, &at)) {
        Vec::new()
    } else if on_another_server(&at, &repo.top) {
        return Err(unsure(t(
            "훅 폴더가 다른 컴퓨터에 있음",
            "the hooks folder is on another computer",
        )));
    } else {
        same_for_git(&at, &repo.top)?;
        hooks(&at, stop)?
    };
    if settings.is_empty() && hooks.is_empty() {
        return Ok((None, commands));
    }
    commands.only_git = false;
    let consent = Consent {
        own: repo.own.clone(),
        seal: Seal::of_write(&repo.own, &settings, &at, &hooks),
        hooks_at: at,
        hooks: hooks.into_iter().map(|h| h.name).collect(),
        settings: shown(&settings, &repo.top),
        with: None,
    };
    Ok((Some(consent), commands))
}

/// `Err`: hdir would look at other hooks than git runs.
fn same_for_git(at: &Path, top: &Path) -> Result<(), Trouble> {
    // (one that is not downloaded is told of when it is read)
    if !cfg!(unix) || cloud::path_not_downloaded(at) {
        return Ok(());
    }
    let odd = |path: &Path| way(path, top) == Way::Odd;
    let entry = || {
        let mut all = std::fs::read_dir(at).into_iter().flatten().flatten();
        all.any(|e| odd(&e.path()))
    };
    if odd(at) || entry() {
        return Err(unsure(t(
            "훅 폴더의 경로가 git에는 다른 곳임 (/proc)",
            "the path of the hooks folder is another place for git (/proc)",
        )));
    }
    Ok(())
}

/// The names of the remotes in the settings.
pub fn remotes(reader: &Reader, repo: &Repo, stop: Stop) -> Result<Vec<Vec<u8>>, Trouble> {
    let done = reader.ok(&gitstat::settings_args(&repo.top), PLAIN, stop)?;
    let name = |s: &Setting| {
        // (git writes the first and the last part in lower case)
        let rest = s.key.strip_prefix(b"remote.")?;
        let name = rest
            .strip_suffix(b".url")
            .or(rest.strip_suffix(b".fetch"))?;
        Some(name.to_vec())
    };
    let all = gitstat::settings(&done.out);
    Ok(all.iter().filter_map(name).collect())
}

/// The hooks that git runs for a commit.
const OF_A_COMMIT: [&str; 7] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "post-index-change",
    "reference-transaction",
    // (it may tidy up at the end)
    "pre-auto-gc",
];

fn of_a_commit(name: &str) -> bool {
    // git finds them in any case there, and on Windows programs too
    if !cfg!(any(windows, target_os = "macos")) {
        return OF_A_COMMIT.contains(&name);
    }
    let name = name.to_lowercase();
    let bare = name.strip_suffix(".exe").filter(|_| cfg!(windows));
    OF_A_COMMIT.contains(&bare.unwrap_or(&name))
}

/// What the repository itself, not the user, says to sign with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// `user.signingKey` as it is written.
    value: String,
    /// It is for ssh, which has a file in it or the key itself.
    ssh: bool,
}

impl Key {
    /// To show: of a key that is written out only its kind and its end.
    pub fn shown(&self) -> String {
        let value = crate::compare_view::sanitize(&self.value);
        let literal = value.strip_prefix("key::");
        let Some(key) = literal.or(value.starts_with("ssh-").then_some(&*value)) else {
            return value;
        };
        let mut words = key.split_whitespace();
        let kind = words.next().unwrap_or_default();
        let blob: Vec<char> = words.next().unwrap_or_default().chars().collect();
        let end: String = blob[blob.len().saturating_sub(8)..].iter().collect();
        let mark = if literal.is_some() { "key::" } else { "" };
        format!("{mark}{kind} …{end}")
    }

    /// Why git is not to be started with it: ssh would open what is no file.
    /// It is only looked at here. (`None` also for one on another server,
    /// which [`judge`] has asked about: looking there tells who the user is.)
    pub fn no_file(
        &self,
        reader: &Reader,
        repo: &Repo,
        stop: Stop,
    ) -> Result<Option<String>, Trouble> {
        let literal = self.value.starts_with("key::") || self.value.starts_with("ssh-");
        if !self.ssh || literal || on_another_server(Path::new(&self.value), &repo.top) {
            return Ok(None);
        }
        // (git knows what `~` is)
        let done = reader.ok(&gitstat::signing_key_args(&repo.top), PLAIN, stop)?;
        let at = done.out.strip_suffix(b"\n").unwrap_or(&done.out).to_vec();
        let at = repo.top.join(of_the_shell(os_from_bytes(at)));
        if std::fs::metadata(&at).is_ok_and(|m| m.is_file()) {
            return Ok(None);
        }
        let shown = self.shown();
        Ok(Some(crate::tr!(
            "커밋하지 않음: 저장소 설정의 서명 열쇠가 없거나 보통 파일이 아님: {shown}",
            "Not committed: the key to sign with in the repository's settings is missing or not a plain file: {shown}"
        )))
    }
}

/// `/c/x` is `c:/x` to the programs that come with git for Windows.
fn of_the_shell(path: std::ffi::OsString) -> PathBuf {
    if cfg!(windows)
        && let Some([b'/', drive, b'/', rest @ ..]) = path.to_str().map(str::as_bytes)
        && drive.is_ascii_alphabetic()
    {
        let rest = String::from_utf8_lossy(rest);
        return format!("{}:/{rest}", char::from(*drive)).into();
    }
    path.into()
}

/// The hooks a commit would run, to show, wherever they are; whether it
/// would be signed; and the repository's own key for that. Blocking.
pub fn for_a_commit(
    reader: &Reader,
    repo: &Repo,
    stop: Stop,
) -> Result<(Vec<String>, bool, Option<Key>), Trouble> {
    let done = reader.ok(&gitstat::settings_args(&repo.top), PLAIN, stop)?;
    let all = gitstat::settings(&done.out);
    let last = |key: &[u8]| all.iter().rfind(|s| s.key.eq_ignore_ascii_case(key));
    let at = reader.ok(&gitstat::hooks_args(&repo.top), PLAIN, stop)?;
    let set = last(b"core.hookspath");
    let found = hooks_folder(&repo.top, &at.out, set).and_then(|at| {
        let ours = set.is_some_and(|set| is_the_users(set, &repo.top, &at));
        if !ours && on_another_server(&at, &repo.top) {
            // ([`judge`] says why)
            return Ok(Vec::new());
        }
        if !ours {
            same_for_git(&at, &repo.top)?;
        }
        hooks(&at, stop)
    });
    let mut names: Vec<String> = match found {
        Ok(hooks) => hooks.into_iter().map(|h| h.name).collect(),
        Err(Trouble::Stopped) => return Err(Trouble::Stopped),
        Err(_) => vec![t("(훅 폴더를 읽지 못함)", "(the hooks folder was not read)").into()],
    };
    names.retain(|n| of_a_commit(n) || n.starts_with('('));
    // git 2.54 has hooks in the settings too
    for s in &all {
        let key = String::from_utf8_lossy(&s.key);
        let event = String::from_utf8_lossy(s.value.as_deref().unwrap_or_default());
        if let Some(name) = key
            .strip_prefix("hook.")
            .and_then(|k| k.strip_suffix(".event"))
            && OF_A_COMMIT.contains(&&*event)
        {
            names.push(format!("{event} ({})", shown_key(name.as_bytes())));
        }
    }
    let signs = last(b"commit.gpgsign").is_some_and(|s| is_true(s.value.as_deref()));
    let key = last(b"user.signingkey").filter(|s| signs && is_the_repositorys(s));
    let key = key.map(|s| Key {
        value: String::from_utf8_lossy(s.value.as_deref().unwrap_or_default()).into_owned(),
        ssh: last(b"gpg.format").is_some_and(|s| s.value.as_deref() == Some(b"ssh")),
    });
    Ok((names, signs, key))
}

/// A setting that is on or off, as git reads it: the key alone is on, and
/// so is a number (`0x1`, `1k`). What is not known to be off is on here.
fn is_true(value: Option<&[u8]>) -> bool {
    let Some(value) = value else { return true };
    let value = String::from_utf8_lossy(value).trim().to_lowercase();
    !matches!(&*value, "" | "false" | "no" | "off" | "0")
}

/// The folder in the answer `out` to [`gitstat::hooks_args`], told from the
/// top, where the command ran. `set`: the setting that names it.
fn hooks_folder(top: &Path, out: &[u8], set: Option<&Setting>) -> Result<PathBuf, Trouble> {
    let at = out.strip_suffix(b"\n").unwrap_or(out);
    // an older git for Windows (2.33) answers `/server/share` for
    // `//server/share`: the setting is believed
    let named = set.and_then(|s| s.value.as_deref()).unwrap_or_default();
    let at = match named {
        [b'/' | b'\\', b'/' | b'\\', ..] if cfg!(windows) => named,
        _ => at,
    };
    // git for Windows makes a name of its own of such bytes
    if cfg!(windows) && std::str::from_utf8(at).is_err() {
        return Err(unsure(t(
            "훅 폴더의 이름을 읽을 수 없음",
            "the name of the hooks folder cannot be read",
        )));
    }
    let at = PathBuf::from(os_from_bytes(at.to_vec()));
    // `C:hooks`: git looks from the top, `join` from hdir's own folder
    if prefix(&at).is_some() && !at.has_root() {
        return Err(unsure(t(
            "훅 폴더의 경로가 온전하지 않음",
            "the path of the hooks folder is not whole",
        )));
    }
    Ok(top.join(at))
}

fn prefix(path: &Path) -> Option<std::path::PrefixComponent<'_>> {
    match path.components().next() {
        Some(std::path::Component::Prefix(p)) => Some(p),
        _ => None,
    }
}

/// Is `path` a `\\server\share` or the like (Windows), and not the one that
/// `top` is on? Only looking there tells the server who the user is.
pub(crate) fn on_another_server(path: &Path, top: &Path) -> bool {
    use std::path::Prefix::{Disk, VerbatimDisk};
    let name = |p: std::path::PrefixComponent| {
        let name = p.as_os_str().to_string_lossy();
        name.replace('/', "\\").to_lowercase()
    };
    prefix(path).is_some_and(|p| {
        !matches!(p.kind(), Disk(_) | VerbatimDisk(_)) && prefix(top).map(name) != Some(name(p))
    })
}

/// Is this a key to sign with that the repository has on another server?
fn key_on_a_server(set: &Setting, top: &Path) -> bool {
    let value = String::from_utf8_lossy(set.value.as_deref().unwrap_or_default());
    set.key.eq_ignore_ascii_case(b"user.signingkey")
        && is_the_repositorys(set)
        && on_another_server(Path::new(&*value), top)
}

fn is_the_repositorys(set: &Setting) -> bool {
    !matches!(&set.scope[..], b"global" | b"system")
}

/// Did the user name the hooks folder `at`, with `set`, for every
/// repository, somewhere outside of this one? Then the hooks are the user's.
fn is_the_users(set: &Setting, top: &Path, at: &Path) -> bool {
    let value = String::from_utf8_lossy(set.value.as_deref().unwrap_or_default());
    // (one that is not whole is looked for from the top of the repository)
    let whole = value.starts_with(['~', '/']) || Path::new(&*value).is_absolute();
    matches!(&set.scope[..], b"global" | b"system")
        && whole
        && (on_another_server(at, top) || !cloud::resolved(at).starts_with(cloud::resolved(top)))
}

fn unsure(why: &str) -> Trouble {
    Trouble::Unsure(why.into())
}

/// A hook, and a hash of its content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hook {
    pub name: String,
    pub hash: String,
}

/// Everything in the folder `at` that git could run, by name. What a hook
/// calls in turn is not known.
fn hooks(at: &Path, stop: Stop) -> Result<Vec<Hook>, Trouble> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let failed = |e: std::io::Error| {
        Trouble::Unsure(crate::tr!(
            "훅 폴더를 읽지 못함: {e}",
            "the hooks folder could not be read: {e}"
        ))
    };
    if cloud::path_not_downloaded(at) {
        return Err(Trouble::Cloud(Halt::NotDownloaded));
    }
    let entries = match std::fs::read_dir(at) {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => return Ok(Vec::new()),
        entries => entries.map_err(failed)?,
    };
    let (mut found, mut left) = (Vec::new(), MOST_OF_HOOKS);
    for entry in entries {
        if stop() {
            return Err(Trouble::Stopped);
        }
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".sample") {
            continue;
        }
        let path = entry.path();
        // (following a link, as git does; one to nothing is no hook)
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() && may_run(&path) => {}
            Ok(_) => continue,
            Err(e) if e.kind() == NotFound => continue,
            Err(e) => return Err(failed(e)),
        }
        let hash = hash(&path, &mut left, stop).map_err(|why| match why {
            Unread::Stopped => Trouble::Stopped,
            Unread::Away => Trouble::Cloud(Halt::NotDownloaded),
            Unread::TooLarge => unsure(t("훅 파일이 너무 큼", "the hooks are too large")),
            Unread::Failed(e) => Trouble::Unsure(crate::tr!(
                "훅 {name}을(를) 읽지 못함: {e}",
                "the hook {name} could not be read: {e}"
            )),
        })?;
        found.push(Hook { name, hash });
    }
    found.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(found)
}

/// What git asks (an access list may allow what the mode does not).
#[cfg(unix)]
fn may_run(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(path.as_os_str().as_bytes())
        // SAFETY: a string that ends with NUL, which `access` only reads.
        .is_ok_and(|p| unsafe { libc::access(p.as_ptr(), libc::X_OK) } == 0)
}

/// Git for Windows runs a hook by its first line, whatever it is allowed.
#[cfg(not(unix))]
fn may_run(_: &Path) -> bool {
    true
}

enum Unread {
    Stopped,
    Away,
    TooLarge,
    Failed(std::io::Error),
}

/// `left`: how much may still be read.
fn hash(path: &Path, left: &mut u64, stop: Stop) -> Result<String, Unread> {
    let (file, _) = cloud::open_here(path, &Asks::UNBIDDEN).map_err(|why| match why {
        cloud::Refused::NotDownloaded => Unread::Away,
        cloud::Refused::NotRegular => Unread::Failed(std::io::ErrorKind::InvalidInput.into()),
        cloud::Refused::Io(e) => Unread::Failed(e),
    })?;
    let mut hash = Sha256::new();
    let mut file = file.take(*left + 1);
    let mut buf = vec![0; 64 * 1024];
    loop {
        if stop() {
            return Err(Unread::Stopped);
        }
        let n = file.read(&mut buf).map_err(Unread::Failed)?;
        if n == 0 {
            return Ok(hash.finalize_hex());
        }
        *left = left.checked_sub(n as u64).ok_or(Unread::TooLarge)?;
        hash.update(&buf[..n]);
    }
}

/// The names of `settings`, each once, with what a command starts.
fn shown(settings: &[Setting], top: &Path) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for s in settings {
        let mut line = shown_key(&s.key);
        let key = String::from_utf8_lossy(&s.key);
        if let Some(value) = &s.value
            && let Some(told) = value_told(&key, &String::from_utf8_lossy(value), top)
        {
            line += &format!(" → {told}");
        }
        if !all.contains(&line) {
            all.push(line);
        }
    }
    all
}

/// Those in `settings`, all of git's list.
fn commands(settings: &[Setting], top: &Path) -> Commands {
    let only_git = !settings.iter().any(|s| {
        let key = String::from_utf8_lossy(&s.key);
        is_command(&key) || key.eq_ignore_ascii_case("core.hookspath")
    });
    let mut lines: Vec<String> = settings
        .iter()
        .filter_map(|s| {
            let value = String::from_utf8_lossy(s.value.as_ref()?);
            let command = command_in(&String::from_utf8_lossy(&s.key), &value)?;
            Some(command.trim().to_string())
        })
        .filter(|command| !command.is_empty())
        // a program and nothing else (`cat`) is shown as it is
        .filter(|v| !matches!(program(v), Some((p, false, _)) if p == *v))
        .collect();
    // (one may be the start of another)
    lines.sort_by_key(|c| std::cmp::Reverse(c.len()));
    let secrets = settings.iter().filter_map(|s| {
        let value = String::from_utf8_lossy(s.value.as_ref()?);
        secrets_in(&String::from_utf8_lossy(&s.key), &value)
    });
    Commands {
        secrets: secrets.flatten().collect(),
        lines,
        top: top.to_path_buf(),
        only_git,
        hooks_at: PathBuf::new(),
        hooks_named: false,
    }
}

impl Commands {
    /// `text`, which git, a filter or a hook wrote, without these: when one
    /// fails, git and the shell name it as it is written, with what may be a
    /// secret.
    pub fn hidden_in(&self, text: &str) -> Result<String, Trouble> {
        let commands = &self.lines;
        // git cuts what it says at 4 kB: such a one is not found again
        if commands.iter().any(|c| c.len() > 2000) {
            return Err(unsure(t(
                "설정에 적힌 명령이 너무 긺",
                "a command in the settings is too long",
            )));
        }
        let mut text = text.to_string();
        for command in commands {
            text = without_command(&text, command, &told(command, &self.top));
        }
        // the shell may name one line of it, or a word, and it got the name of
        // the file in place of `%f`
        let mut parts: Vec<&str> = Vec::new();
        for command in commands {
            let named = program(command).map(|(p, ..)| p);
            let words = command
                .split(|c: char| c.is_whitespace() || ";&|()<>\"'`".contains(c))
                .flat_map(|w| w.split("%f"));
            // (`clean` is a word of any text)
            parts.extend(words.filter(|w| {
                named.as_deref() != Some(*w)
                    && !w.chars().all(|c| c.is_ascii_lowercase() || c == '-')
            }));
            parts.extend(command.lines().flat_map(|l| l.split("%f")).filter(|l| {
                let l = l.trim();
                l.contains(char::is_whitespace) || l.contains('=')
            }));
        }
        let mut parts: Vec<&str> = parts.into_iter().map(str::trim).collect();
        parts.retain(|p| p.len() >= 4);
        parts.sort_by_key(|p| std::cmp::Reverse(p.len()));
        parts.dedup();
        let hidden = t("(값 숨김)", "(value hidden)");
        for part in parts {
            text = text.replace(part, hidden);
        }
        Ok(text)
    }
}

/// `text` with `told` in place of `command`, as it is written or as the
/// shell got it: with the name of a file for each `%f`. That may hold
/// anything, so rather too much is taken out than too little.
fn without_command(text: &str, command: &str, told: &str) -> String {
    let mut pieces = command.split("%f");
    let first = pieces.next().unwrap_or_default();
    let rest: Vec<&str> = pieces.collect();
    if rest.is_empty() || first.trim().is_empty() {
        return text.replace(command, told);
    }
    let (mut out, mut left) = (String::new(), text);
    while let Some(at) = left.find(first) {
        let mut end = at + first.len();
        let whole = rest.iter().all(|piece| {
            let found = left[end..].find(piece);
            end += found.map_or(0, |i| i + piece.len());
            found.is_some()
        });
        out += &left[..at];
        out += if whole { told } else { first };
        left = &left[if whole { end } else { at + first.len() }..];
    }
    out + left
}

/// Is the value of `key` a command line git runs?
fn is_command(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let section = key.split('.').next().unwrap_or_default();
    let var = key.rsplit('.').next().unwrap_or_default();
    matches!(
        (section, var),
        ("filter", "clean" | "smudge" | "process")
            | ("core", "sshcommand" | "fsmonitor")
            | ("hook", "command")
            | ("gpg", "program" | "defaultkeycommand")
    )
}

/// The command line in the value of `key`; of a helper that git finds by its
/// name, with that. (Those behind [`is_command`] run with a remote alone.)
fn command_in(key: &str, value: &str) -> Option<String> {
    let lower = key.to_ascii_lowercase();
    let section = lower.split('.').next().unwrap_or_default();
    let var = lower.rsplit('.').next().unwrap_or_default();
    Some(match (section, var) {
        ("remote", "receivepack" | "uploadpack") | ("core", "askpass") => value.into(),
        ("remote", "vcs") => format!("git-remote-{value}"),
        // `program for domain`
        ("core", "gitproxy") => value.split(" for ").next().unwrap_or_default().into(),
        ("credential", "helper") => match value.strip_prefix('!') {
            Some(command) => command.into(),
            None if is_whole(value) => value.into(),
            None => format!("git-credential-{value}"),
        },
        _ if is_command(key) => value.into(),
        _ => return None,
    })
}

/// Is it one that says which proxy to go by?
fn is_proxy(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let of = key.split('.').next().unwrap_or_default();
    matches!(of, "http" | "remote") && key.ends_with(".proxy")
}

/// The address of a proxy without its login; `None` where that is not clear.
fn proxy_told(value: &str) -> Option<String> {
    let shown = match value.contains("://") {
        true => crate::git_push::without_login(value)?,
        // (it needs no scheme to have a login)
        false => {
            let (login, rest) = match value.rsplit_once('@') {
                Some((_, rest)) => ("…@", rest),
                None => ("", value),
            };
            match rest.find(['?', '#']) {
                Some(at) => format!("{login}{}?…", &rest[..at]),
                None => format!("{login}{rest}"),
            }
        }
    };
    let whole = shown.len() <= 200 && crate::compare_view::sanitize(&shown) == shown;
    whole.then_some(shown)
}

/// What git may repeat of the `value` of `key`, and what to show for it.
fn secrets_in(key: &str, value: &str) -> Option<Vec<(String, String)>> {
    let hidden = || t("(값 숨김)", "(value hidden)").to_string();
    if is_proxy(key) {
        let shown = proxy_told(value).unwrap_or_else(hidden);
        return (shown != value).then(|| crate::git_push::login_in(value, shown));
    }
    // (a shorter one is a word of any text)
    let option = key.eq_ignore_ascii_case("push.pushoption") && value.len() >= 4;
    option.then(|| vec![(value.to_string(), hidden())])
}

/// Does `path` start at a root, here or on Windows?
fn is_whole(path: &str) -> bool {
    path.starts_with(['/', '\\'])
        || matches!(path.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())
}

/// What to show of the `value` of `key`, where it says what runs or where
/// the data goes.
fn value_told(key: &str, value: &str, top: &Path) -> Option<String> {
    let hidden = || t("(값 숨김)", "(value hidden)").to_string();
    if value.is_empty() {
        return None;
    }
    let lower = key.to_ascii_lowercase();
    let section = lower.split('.').next().unwrap_or_default();
    let var = lower.rsplit('.').next().unwrap_or_default();
    match (section, var) {
        _ if is_proxy(key) => Some(proxy_told(value).unwrap_or_else(hidden)),
        ("push", "pushoption") => Some(hidden()),
        ("remote", "tagopt") if value == "--tags" => Some(
            t(
                "fetch가 원격의 태그를 모두 받음",
                "a fetch gets all tags there",
            )
            .into(),
        ),
        // no shell cuts these: all of it is the program
        ("core", "askpass" | "gitproxy") => {
            let all = command_in(key, value)?;
            let one = program(&all).is_some_and(|(program, ..)| program == all);
            Some(if one { told(&all, top) } else { hidden() })
        }
        _ => command_in(key, value).map(|command| told(&command, top)),
    }
}

/// What the command line `command` starts, to show: the program as it is
/// written, with its folder (one of another place may have the same name),
/// and whether it is in the repository at `top`. Its arguments and the
/// variables in front may be secrets: only that there is more is told, where
/// that decides what runs.
fn told(command: &str, top: &Path) -> String {
    let Some((program, variables, rest)) = program(command) else {
        return t("(값 숨김)", "(value hidden)").into();
    };
    let name = program.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut text = program.clone();
    if is_inside(&program, top) {
        text += t(" (이 저장소 안)", " (in this repository)");
    }
    if variables {
        text += t(" (앞의 변수는 숨김)", " (variables in front hidden)");
    }
    if runs_others(name) || rest.contains([';', '&', '|', '`', '$', '(', '<', '>', '\n']) {
        text += t(" (실행할 명령은 숨김)", " (the command it runs is hidden)");
    }
    text
}

/// Is `path` a path of something below `top`? One that is only a name is
/// looked for on the PATH; git starts the others at the top.
fn is_inside(path: &str, top: &Path) -> bool {
    let path = path.replace('\\', "/");
    let top = top.to_string_lossy().replace('\\', "/");
    let below = match path.strip_prefix(top.trim_end_matches('/')) {
        Some(below) if below.starts_with('/') => below,
        _ if path.starts_with(['/', '~']) || path.contains(':') || !path.contains('/') => {
            return false;
        }
        _ => &path,
    };
    let mut depth = 0;
    below.split('/').all(|part| {
        depth += match part {
            "" | "." => 0,
            ".." => -1,
            _ => 1,
        };
        depth >= 0
    })
}

/// A program whose arguments say what runs: its own name tells nothing.
fn runs_others(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    // `python3.12`
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-'));
    const THEM: &[&str] = &[
        "sh",
        "bash",
        "zsh",
        "dash",
        "ksh",
        "ash",
        "fish",
        "csh",
        "tcsh",
        "busybox",
        "toybox",
        "env",
        "cmd",
        "powershell",
        "pwsh",
        "cscript",
        "wscript",
        "mshta",
        "rundll",
        "wsl",
        "python",
        "pythonw",
        "py",
        "perl",
        "ruby",
        "node",
        "php",
        "lua",
        "java",
        "dotnet",
        "deno",
        "bun",
        "npx",
        "npm",
        "pnpm",
        "yarn",
        "uv",
        "uvx",
        "osascript",
        "awk",
        "gawk",
        "exec",
        "eval",
        "command",
        "source",
        "nohup",
        "setsid",
        "nice",
        "ionice",
        "time",
        "timeout",
        "stdbuf",
        "xargs",
        "find",
        "sudo",
        "doas",
        "su",
        "ssh",
        "docker",
        "podman",
        "git",
        "",
    ];
    THEM.contains(&name)
}

/// The program that `command` starts, whether variables are set in front,
/// and what is behind it. `None` when it does not look like a program or a
/// path, or what is in front is more than plain words: a shell would cut it
/// elsewhere.
fn program(command: &str) -> Option<(String, bool, &str)> {
    let mut left = command.trim_start();
    let mut variables = false;
    loop {
        let (word, rest) = first_word(left)?;
        let assigns = word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        if assigns {
            if word.contains(['\\', '$', '`', '(']) {
                return None;
            }
            variables = true;
            left = rest.trim_start();
            continue;
        }
        return (word.len() <= 160 && is_plain(&word)).then_some((word, variables, rest));
    }
}

/// Does each part of the path `word` look like a name, not like a secret?
fn is_plain(word: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+');
    let is_drive = |part: &str| {
        let part = part.as_bytes();
        part.len() == 2 && part[0].is_ascii_alphabetic() && part[1] == b':'
    };
    !word.ends_with(['/', '\\'])
        && word.split(['/', '\\']).enumerate().all(|(i, part)| {
            part.len() <= 32 && part.chars().all(plain) || i == 0 && (part == "~" || is_drive(part))
        })
}

/// The first word of `line` without its quotes, and what follows. `None`
/// when there is none, or a quote does not end.
fn first_word(line: &str) -> Option<(String, &str)> {
    let mut word = String::new();
    let mut quote = None;
    for (at, c) in line.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c.is_whitespace() => return Some((word, &line[at..])),
            None => word.push(c),
        }
    }
    (quote.is_none() && !word.is_empty()).then_some((word, ""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_run::testrepo::{commit_all, reader, repo, write};
    use crate::gitstat::testgit::git;
    use crate::gitstat::{Done, RunError};

    #[test]
    fn a_command_is_taken_out_as_the_shell_got_it() {
        let out = |text: &str, command: &str| without_command(text, command, "<./up>");
        assert_eq!(out("'./up %f x' failed", "./up %f x"), "'<./up>' failed");
        assert_eq!(
            out("./up 'a b' x: 1: ./up 'c' x!", "./up %f x"),
            "<./up>: 1: <./up>!"
        );
        assert_eq!(out("./up 'a' to 'a' x.", "./up %f to %f x"), "<./up>.");
        // not all of it is there
        assert_eq!(out("./up 'a' y ./up ", "./up %f x"), "./up 'a' y ./up ");
        assert_eq!(out("up --k; up --k", "up --k"), "<./up>; <./up>");
        assert_eq!(out("%f x", "%f x"), "<./up>");
    }

    /// An answer that may not be whole is no "nothing would run".
    #[test]
    fn an_answer_without_its_end_is_an_error() {
        let Some(tmp) = repo() else { return };
        let repo = reader().open(tmp.path(), &|_| true, NEVER).unwrap();
        let ends = [RunError::NoEnd, RunError::TimedOut, RunError::Missing];
        for (at, end) in (0..2).flat_map(|at| ends.clone().map(|end| (at, end))) {
            let calls = std::sync::atomic::AtomicUsize::new(0);
            let its = end.clone();
            let run: crate::git_run::Run = std::sync::Arc::new(move |_, _, _| {
                if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == at {
                    return Err(its.clone());
                }
                Ok(Done {
                    code: Some(0),
                    ..Done::default()
                })
            });
            let got = needs(&Reader::new(run, None), &repo, NEVER);
            assert_eq!(got.unwrap_err(), end.into(), "{at}");
        }
    }

    #[test]
    fn the_hooks_of_a_commit_are_known_by_the_names_git_finds() {
        assert!(of_a_commit("pre-commit") && of_a_commit("pre-auto-gc"));
        assert!(!of_a_commit("pre-push") && !of_a_commit("pre-commit.old"));
        let any_case = cfg!(any(windows, target_os = "macos"));
        assert_eq!(of_a_commit("Pre-Commit"), any_case);
        assert_eq!(of_a_commit("pre-commit.exe"), cfg!(windows));
    }

    fn needs(reader: &Reader, repo: &Repo, stop: Stop) -> Result<Option<Consent>, Trouble> {
        judge(reader, repo, stop).map(|(consent, _)| consent)
    }

    const NEVER: Stop<'static> = &|| false;

    /// `/proc/self/cwd` is the top of the repository for git, not for hdir.
    #[cfg(target_os = "linux")]
    #[test]
    fn hooks_that_only_git_would_find_stop_every_write() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        let r = reader();
        let refused = || {
            let repo = r.open(d, &|_| true, NEVER).unwrap();
            assert!(matches!(needs(&r, &repo, NEVER), Err(Trouble::Unsure(_))));
        };
        git(d, &["config", "core.hooksPath", "/proc/self/cwd/hk"]);
        refused();
        git(d, &["config", "--unset", "core.hooksPath"]);
        let hooks = d.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::os::unix::fs::symlink("/proc/self/cwd/x", hooks.join("pre-commit")).unwrap();
        refused();
    }

    fn asked(dir: &Path) -> Option<Consent> {
        let r = reader();
        let repo = r.open(dir, &|_| true, NEVER).unwrap();
        needs(&r, &repo, NEVER).unwrap()
    }

    fn hook(at: &Path, name: &str, text: &str) {
        write(at, name, text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let run = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(at.join(name), run).unwrap();
        }
    }

    #[test]
    fn a_plain_repository_needs_no_yes() {
        let Some(tmp) = repo() else { return };
        // the samples git puts there are no hooks
        hook(tmp.path(), ".git/hooks/pre-commit.sample", "#!/bin/sh\n");
        std::fs::create_dir_all(tmp.path().join(".git/hooks/folder")).unwrap();
        assert_eq!(asked(tmp.path()), None);
        std::fs::remove_dir_all(tmp.path().join(".git/hooks")).unwrap();
        assert_eq!(asked(tmp.path()), None);
    }

    #[test]
    fn a_hook_is_told_and_another_content_is_another_question() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        hook(d, ".git/hooks/pre-commit", "#!/bin/sh\n");
        let one = asked(d).unwrap();
        assert_eq!(one.hooks, ["pre-commit"]);
        assert!(one.hooks_at.ends_with("hooks") && one.settings.is_empty());
        assert_eq!(
            asked(d).unwrap(),
            one,
            "the same as long as nothing changes"
        );
        hook(d, ".git/hooks/pre-commit", "#!/bin/zh\n");
        let two = asked(d).unwrap();
        assert_ne!(two.seal, one.seal);
        hook(d, ".git/hooks/post-commit", "#!/bin/sh\n");
        let three = asked(d).unwrap();
        assert_eq!(three.hooks, ["post-commit", "pre-commit"]);
        assert_ne!(three.seal, two.seal);
    }

    #[cfg(unix)]
    #[test]
    fn what_git_would_not_run_is_no_hook() {
        let Some(tmp) = repo() else { return };
        let hooks = tmp.path().join(".git/hooks");
        write(tmp.path(), ".git/hooks/pre-commit", "#!/bin/sh\n");
        std::os::unix::fs::symlink("no-such", hooks.join("commit-msg")).unwrap();
        assert_eq!(asked(tmp.path()), None);
        // a link to one is
        hook(tmp.path(), "real", "#!/bin/sh\n");
        std::os::unix::fs::symlink("../../real", hooks.join("post-merge")).unwrap();
        assert_eq!(asked(tmp.path()).unwrap().hooks, ["post-merge"]);
    }

    /// husky and others: the folder is the repository's to name. (A read
    /// switches it off, which must not be what is asked here.)
    #[test]
    fn the_hooks_are_looked_for_where_git_does() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        hook(d, "team/한글 hooks/pre-push", "#!/bin/sh\n");
        assert_eq!(asked(d), None);
        git(d, &["config", "core.hooksPath", "team/한글 hooks"]);
        let one = asked(d).unwrap();
        assert_eq!(one.hooks, ["pre-push"]);
        // also from a folder below, and from another work tree
        std::fs::create_dir_all(d.join("sub/deep")).unwrap();
        assert_eq!(asked(&d.join("sub/deep")).unwrap(), one);
        git(d, &["config", "--unset", "core.hooksPath"]);
        write(d, "a", "1\n");
        commit_all(d, "one");
        hook(d, ".git/hooks/pre-push", "#!/bin/sh\n");
        let other = tempfile::tempdir().unwrap();
        let tree = other.path().join("tree");
        git(d, &["worktree", "add", "-q", tree.to_str().unwrap()]);
        assert_eq!(asked(&tree).unwrap().hooks, ["pre-push"]);
    }

    /// A folder of hooks that the user set for every repository is the
    /// user's own; one named from the repository's top is not.
    #[test]
    fn the_hooks_of_the_user_are_not_asked_about() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        let mine = tempfile::tempdir().unwrap();
        hook(mine.path(), "pre-commit", "#!/bin/sh\n");
        hook(d, "team/pre-commit", "#!/bin/sh\n");
        let places = mine.path().join("config");
        let inside = d.join("team");
        // outside, but another folder for each repository
        let beside = format!("../{}", mine.path().file_name().unwrap().to_str().unwrap());
        for (at, asks) in [
            (mine.path().to_str().unwrap(), false),
            ("team", true),
            (&beside, true),
            (inside.to_str().unwrap(), true),
        ] {
            let at = at.replace('\\', "/");
            std::fs::write(&places, format!("[core]\n\thooksPath = \"{at}\"\n")).unwrap();
            let r = crate::git_run::testrepo::reader_with(&places);
            let repo = r.open(d, &|_| true, NEVER).unwrap();
            let one = needs(&r, &repo, NEVER).unwrap();
            assert_eq!(one.is_some(), asks, "{at}");
        }
        // the same place, named by the repository
        git(
            d,
            &["config", "core.hooksPath", mine.path().to_str().unwrap()],
        );
        assert_eq!(
            asked(d).unwrap().hooks,
            ["config", "pre-commit"][usize::from(cfg!(unix))..]
        );
    }

    /// The name of the folder is not known, or asking after it would tell
    /// another computer who is here.
    #[cfg(windows)]
    #[test]
    fn a_hooks_folder_that_cannot_be_looked_at_is_not_passed_over() {
        let Some(tmp) = repo() else { return };
        let config = tmp.path().join(".git/config");
        let plain = std::fs::read(&config).unwrap();
        for at in [&b"h\xe9x"[..], b"//example.invalid/s/h", b"C:hk"] {
            let text = [&plain[..], b"[core]\n\thooksPath = ", at, b"\n"].concat();
            std::fs::write(&config, text).unwrap();
            let r = reader();
            let repo = r.open(tmp.path(), &|_| true, NEVER).unwrap();
            let why = needs(&r, &repo, NEVER).unwrap_err();
            assert!(matches!(why, Trouble::Unsure(_)), "{why:?}");
        }
    }

    /// The company's own share is the user's choice, and is not looked at
    /// here: nobody is there.
    #[cfg(windows)]
    #[test]
    fn the_hooks_of_the_user_may_be_on_a_server() {
        let Some(tmp) = repo() else { return };
        let mine = tempfile::tempdir().unwrap();
        let places = mine.path().join("config");
        std::fs::write(&places, "[core]\n\thooksPath = //example.invalid/s/h\n").unwrap();
        let r = crate::git_run::testrepo::reader_with(&places);
        let repo = r.open(tmp.path(), &|_| true, NEVER).unwrap();
        assert_eq!(needs(&r, &repo, NEVER).unwrap(), None);
    }

    /// What git 2.33 for Windows answers: a slash is gone.
    #[cfg(windows)]
    #[test]
    fn a_server_is_known_by_the_setting_when_git_answers_with_less() {
        let top = Path::new("C:/r");
        for named in ["//srv/share/h", r"\\srv\share\h"] {
            let set = |scope: &str| Setting {
                scope: scope.into(),
                key: b"core.hookspath".to_vec(),
                value: Some(named.into()),
            };
            let local = set("local");
            let at = hooks_folder(top, b"/srv/share/h\n", Some(&local)).unwrap();
            assert!(on_another_server(&at, top), "{named}: {at:?}");
            assert!(!is_the_users(&local, top, &at));
            assert!(is_the_users(&set("global"), top, &at), "{named}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_server_is_the_same_however_it_is_written() {
        let on = |a: &str, b: &str| on_another_server(Path::new(a), Path::new(b));
        assert!(!on(r"\\Srv\Share\r\h", "//srv/share/r"));
        assert!(!on(r"C:\r\h", r"D:\r"));
        assert!(on(r"\\srv\other\h", r"\\srv\share\r"));
        assert!(on(r"\\srv\share\h", r"C:\r"));
        assert!(on(r"\\.\pipe\h", r"C:\r"));
    }

    #[test]
    fn hooks_too_large_to_look_at_are_not_passed_over() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        hook(d, ".git/hooks/pre-commit", "#!/bin/sh\n");
        let file = std::fs::File::options()
            .write(true)
            .open(d.join(".git/hooks/pre-commit"));
        file.unwrap().set_len(MOST_OF_HOOKS + 1).unwrap();
        let r = reader();
        let repo = r.open(d, &|_| true, NEVER).unwrap();
        let why = needs(&r, &repo, NEVER).unwrap_err();
        assert!(matches!(why, Trouble::Unsure(_)), "{why:?}");
    }

    #[test]
    fn settings_are_told_without_their_values() {
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        let set = |key: &str, value: &str| git(d, &["config", key, value]);
        set(
            "filter.f.clean",
            "TOKEN='s3 cret' /opt/x/git-lfs clean -- %f --key=s3cret",
        );
        set("strange.key", "s3cret");
        set("hook.x.command", "\"./my tools/run it\" s3cret");
        set("branch.main.remote", "origin");
        let one = asked(d).unwrap();
        assert!(one.hooks.is_empty());
        assert_eq!(
            one.settings,
            [
                "filter.f.clean → /opt/x/git-lfs (앞의 변수는 숨김)",
                "strange.key",
                "hook.x.command → (값 숨김)"
            ]
        );
        assert!(!format!("{one:?}").contains("cret"));
        set("strange.key", "other");
        assert_ne!(asked(d).unwrap().seal, one.seal);
    }

    #[test]
    fn what_a_push_runs_or_goes_by_is_told() {
        let hidden = "(값 숨김)";
        let run = "(실행할 명령은 숨김)";
        for (key, value, want) in [
            ("remote.o.receivepack", "/opt/rp --k=secret", "/opt/rp"),
            ("remote.o.uploadpack", "./up", "./up (이 저장소 안)"),
            ("remote.o.vcs", "hg", "git-remote-hg"),
            (
                "remote.o.tagopt",
                "--tags",
                "fetch가 원격의 태그를 모두 받음",
            ),
            (
                "credential.helper",
                "store --file secret",
                "git-credential-store",
            ),
            (
                "credential.https://h.helper",
                "/opt/x/help me",
                "/opt/x/help",
            ),
            ("credential.helper", "C:\\x\\help.exe", "C:\\x\\help.exe"),
            (
                "credential.helper",
                "!./tools/x secret",
                "./tools/x (이 저장소 안)",
            ),
            ("credential.helper", "!sh -c secret", &format!("sh {run}")),
            ("credential.helper", "!f() { echo secret; }; f", hidden),
            (
                "credential.helper",
                "x | secret",
                &format!("git-credential-x {run}"),
            ),
            ("core.askPass", "/opt/ask", "/opt/ask"),
            // (no shell cuts it: the program is all of it)
            ("core.askPass", "/opt/ask me", hidden),
            ("core.gitProxy", "/opt/proxy for h", "/opt/proxy"),
            ("core.gitProxy", "/opt/proxy secret", hidden),
            ("http.proxy", "http://me:secret@p:80", "http://…@p:80"),
            ("http.https://h/.proxy", "me:secret@p:80", "…@p:80"),
            ("remote.o.proxy", "socks5h://p:80", "socks5h://p:80"),
            ("http.proxy", "http://me:sec/ret@p", hidden),
            ("http.proxy", "p:80?token=secret", "p:80?…"),
            ("http.proxy", "me:secret@p:80#secret", "…@p:80?…"),
            ("http.proxy", "p\u{202e}q", hidden),
            ("push.pushOption", "secret", hidden),
        ] {
            let told = value_told(key, value, Path::new("/r"));
            assert_eq!(told.as_deref(), Some(want), "{key} {value}");
        }
        for key in ["strange.key", "http.sslCert", "remote.o.url"] {
            assert_eq!(value_told(key, "secret", Path::new("/r")), None, "{key}");
        }
        // (an empty one clears the list)
        assert_eq!(value_told("credential.helper", "", Path::new("/r")), None);
    }

    #[test]
    fn a_proxy_and_a_push_option_are_taken_out_of_what_git_says() {
        let set = |key: &str, value: &str| Setting {
            scope: b"global".to_vec(),
            key: key.into(),
            value: Some(value.into()),
        };
        let all = [
            set("http.proxy", "http://me:SECRETPW@p:1?token=QSECRET"),
            set("http.https://h/.proxy", "you:OTHERPW@p:2"),
            set("remote.o.proxy", "http://x:ab@p:3/p@th"),
            set("push.pushOption", "ci.token=OPTION"),
            set("push.pushOption", "a"),
        ];
        let secrets = commands(&all, Path::new("/r")).secrets;
        let hide = |text: &str| crate::git_push::without(text.into(), &secrets);
        assert_eq!(
            hide("Invalid proxy URL 'http://me:SECRETPW@p:1?token=QSECRET': no"),
            "Invalid proxy URL 'http://…@p:1?…': no"
        );
        for text in [
            "bad password SECRETPW",
            "?token=QSECRET",
            "me:SECRETPW@p",
            "you:OTHERPW@p:2",
            "OTHERPW",
            "http://x:ab@p:3/p@th",
            "x:ab@p",
            "remote: unknown option ci.token=OPTION",
        ] {
            let out = hide(text);
            for secret in ["SECRET", "OTHER", "x:ab", "OPTION"] {
                assert!(!out.contains(secret), "{text} -> {out}");
            }
        }
        // a short one that is a word is not taken out of another word
        let pass = crate::git_push::login_in("http://me:pass@p", "http://…@p".into());
        let out = crate::git_push::without("no password (pass) at me:pass@p".into(), &pass);
        assert_eq!(out, "no password (…) at …@p");
        // what is too short to be told from a word stays
        let plain = "remote: a table at p:1 about me";
        assert_eq!(hide(plain), plain);
    }

    /// A program for a push says nothing in the other git commands: what
    /// they tell stays git's own.
    #[test]
    fn a_program_of_a_push_is_hidden_and_counts_for_a_push_alone() {
        let set = |key: &str, value: &str| Setting {
            scope: b"global".to_vec(),
            key: key.into(),
            value: Some(value.into()),
        };
        let helper = [set("credential.helper", "!/opt/x TOKEN=geheim")];
        let commands = commands(&helper, Path::new("/r"));
        assert!(commands.only_git);
        let text = commands.hidden_in("/opt/x TOKEN=geheim: not found");
        assert!(!text.unwrap().contains("geheim"));
        // an empty one clears what was set, and hides nothing
        let none = super::commands(&[set("core.askPass", "")], Path::new("/r"));
        assert_eq!(none.hidden_in("all of it").unwrap(), "all of it");
    }

    /// The yes for looking is of the same settings, and is not this one.
    #[test]
    fn a_yes_for_looking_is_none_for_writing() {
        let Some(tmp) = repo() else { return };
        git(tmp.path(), &["config", "strange.key", "1"]);
        let r = reader();
        let Err(Trouble::Settings(look)) = r.open(tmp.path(), &|_| false, NEVER) else {
            panic!("it is to ask");
        };
        assert_ne!(asked(tmp.path()).unwrap().seal, look.ask.unwrap().1);
    }

    /// Enough to see that it is not the program it looks like, and nothing
    /// that may be a secret.
    #[test]
    fn of_a_command_is_told_what_starts() {
        let run = "(실행할 명령은 숨김)";
        let set = "(앞의 변수는 숨김)";
        let here = "(이 저장소 안)";
        let hidden = "(값 숨김)";
        for (command, want) in [
            ("git-lfs clean -- %f", "git-lfs"),
            ("/opt/x/git-lfs clean", "/opt/x/git-lfs"),
            ("~/bin/x", "~/bin/x"),
            ("C:\\tools\\git-lfs.exe clean", "C:\\tools\\git-lfs.exe"),
            ("./tools/git-lfs", &format!("./tools/git-lfs {here}")),
            ("a/../b x", &format!("a/../b {here}")),
            ("a/../../b", "a/../../b"),
            ("/r/tools/x", &format!("/r/tools/x {here}")),
            ("/r/../x", "/r/../x"),
            ("/rest/x", "/rest/x"),
            ("  sh -c 'secret'", &format!("sh {run}")),
            ("/usr/bin/env A=1 x", &format!("/usr/bin/env {run}")),
            ("PowerShell.EXE -c x", &format!("PowerShell.EXE {run}")),
            ("python3.12 x", &format!("python3.12 {run}")),
            ("git-lfs clean; secret", &format!("git-lfs {run}")),
            ("git-lfs `secret`", &format!("git-lfs {run}")),
            ("git-lfs clean\nsecret", &format!("git-lfs {run}")),
            ("A=secret B=\"se cret\" prog x", &format!("prog {set}")),
            ("PATH=/tmp/x ./sh y", &format!("./sh {here} {set} {run}")),
            ("\"C:\\Program Files\\x.exe\" clean", hidden),
            ("A=secret", hidden),
            ("", hidden),
            ("https://me:secret@host/x?y", hidden),
            ("https://host/secret", hidden),
            ("TOKEN+=a/secret git-lfs", hidden),
            ("--token=a/secret", hidden),
            ("me:tok@host:a/secret", hidden),
            ("TOKEN=my\\ secret git-lfs clean", hidden),
            ("TOKEN=\"a\\\" secret \\\"b\" git-lfs", hidden),
            ("TOKEN=$(vault secret x) git-lfs", hidden),
            ("TOKEN=`vault secret x` git-lfs", hidden),
            ("$HOME/x", hidden),
            ("$(secret)", hidden),
            ("'secret", hidden),
            ("ghp_0123456789abcdefghijABCDEFGHIJ0123456", hidden),
            ("/ghp_0123456789abcdefghijABCDEFGHIJ0123456/x", hidden),
            ("한글", hidden),
        ] {
            assert_eq!(told(command, Path::new("/r")), want, "{command}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_that_may_not_run_any_more_is_another_question() {
        use std::os::unix::fs::PermissionsExt;
        let Some(tmp) = repo() else { return };
        let d = tmp.path();
        hook(d, ".git/hooks/pre-commit", "#!/bin/sh\n");
        hook(d, ".git/hooks/commit-msg", "#!/bin/sh\n");
        let one = asked(d).unwrap();
        let off = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(d.join(".git/hooks/commit-msg"), off).unwrap();
        let two = asked(d).unwrap();
        assert_eq!(two.hooks, ["pre-commit"]);
        assert_ne!(one.seal, two.seal);
    }

    /// There nothing says that a file may run: its first line does, or its
    /// ending.
    #[cfg(windows)]
    #[test]
    fn every_file_there_is_a_hook_on_windows() {
        let Some(tmp) = repo() else { return };
        write(tmp.path(), ".git/hooks/pre-commit", "#!/bin/sh\n");
        write(tmp.path(), ".git/hooks/pre-push.exe", "MZ");
        assert_eq!(
            asked(tmp.path()).unwrap().hooks,
            ["pre-commit", "pre-push.exe"]
        );
    }

    #[test]
    fn a_long_hook_is_not_read_to_its_end_when_nobody_waits() {
        let tmp = tempfile::tempdir().unwrap();
        hook(tmp.path(), "pre-commit", &"x".repeat(1024 * 1024));
        let asked = std::cell::Cell::new(0);
        let stop = || {
            asked.set(asked.get() + 1);
            asked.get() > 3
        };
        assert_eq!(hooks(tmp.path(), &stop), Err(Trouble::Stopped));
    }
}
