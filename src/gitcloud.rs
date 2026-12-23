//! Repositories in cloud folders (HDIR-327): the automatic `git status` reads
//! tracked files whose stat data differs from the index (as in every
//! repository synced from another computer), and reading a file that is not
//! downloaded downloads it. What git would read is asked about first, by its
//! marks alone.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::cloud::{AwayPath, Os, Rules};

/// The most files asked about for one answer, and the longest it may take.
pub const MAX_ASKED: usize = 20_000;
pub const MAX_TIME: Duration = Duration::from_millis(500);
/// The most files left out of a status one by one, and the most UTF-16 units
/// of their arguments together (Windows takes 32,767 for a whole command).
pub const MAX_LEFT_OUT: usize = 100;
pub const MAX_LEFT_OUT_UNITS: usize = 16_000;

/// How the file system is asked; tests give their own.
#[derive(Clone)]
pub struct Ask {
    /// Is the folder in a tree that a cloud provider syncs?
    pub synced: Arc<dyn Fn(&Path) -> bool + Send + Sync>,
    pub away: AwayPath,
    /// Windows: the entries of a folder that are not simply there. One
    /// listing tells of all of them, for what asking about one file takes.
    pub listed: Option<Listed>,
}

/// What a tracked name is on the disk, as far as git's reading goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    There,
    /// git reads the link itself and goes no further.
    Link,
    AwayFile,
    AwayFolder,
}

/// The entries (see [`key`]) of a folder that are not [`Look::There`].
pub type Listed = Arc<dyn Fn(&Path) -> HashMap<String, Look> + Send + Sync>;

/// A name as Windows compares it.
pub fn key(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

#[cfg(windows)]
fn listed_away(dir: &Path) -> HashMap<String, Look> {
    use std::os::windows::fs::MetadataExt;
    let look = |e: std::fs::DirEntry| {
        // (what the listing gave: the entry is not opened)
        let md = e.metadata().ok()?;
        let look = if md.is_symlink() {
            Look::Link
        } else if !crate::cloud::recall_attributes(md.file_attributes()) {
            return None;
        } else if md.is_dir() {
            Look::AwayFolder
        } else {
            Look::AwayFile
        };
        Some((key(&e.file_name()), look))
    };
    let entries = std::fs::read_dir(crate::platform::exact(dir));
    let entries = entries.into_iter().flatten().flatten();
    entries.filter_map(look).collect()
}

impl Ask {
    /// Nothing to ask on Linux, which marks no file as not downloaded.
    pub fn on(os: Os) -> Option<Ask> {
        (os != Os::Linux).then(|| Ask {
            synced: Arc::new(|dir| Rules::real().synced(&crate::cloud::resolved(dir))),
            away: Arc::new(crate::cloud::path_not_downloaded),
            #[cfg(windows)]
            listed: Some(Arc::new(listed_away)),
            #[cfg(not(windows))]
            listed: None,
        })
    }
}

/// Why git is not asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    NotDownloaded,
    TooMany,
    /// Nobody looks at the folder any more.
    Stopped,
}

/// What may still be asked for one answer.
pub struct Budget<'a> {
    pub left: usize,
    pub end: Instant,
    pub clock: &'a dyn Fn() -> Instant,
    pub stop: &'a dyn Fn() -> bool,
}

impl Budget<'_> {
    /// Is `path` not downloaded? An error when no more may be asked.
    fn away(&mut self, ask: &Ask, path: &Path) -> Result<bool, Halt> {
        self.one_more()?;
        Ok((ask.away)(path))
    }

    fn one_more(&mut self) -> Result<(), Halt> {
        if (self.stop)() {
            return Err(Halt::Stopped);
        }
        if self.left == 0 || (self.clock)() >= self.end {
            return Err(Halt::TooMany);
        }
        self.left -= 1;
        Ok(())
    }

    /// `path` is one that git reads in any case.
    fn need(&mut self, ask: &Ask, path: &Path) -> Result<(), Halt> {
        if self.away(ask, path)? {
            return Err(Halt::NotDownloaded);
        }
        Ok(())
    }

    /// Each folder on the way from `base` to `rel`, then `rel`: looking up a
    /// name in a folder that is not downloaded fetches its listing.
    fn need_way(&mut self, ask: &Ask, base: &Path, rel: &Path) -> Result<(), Halt> {
        let mut at = base.to_path_buf();
        for part in rel.components() {
            at.push(part);
            self.need(ask, &at)?;
        }
        Ok(())
    }
}

/// Files whose rules git applies: read whatever the status is limited to.
const RULES: [&str; 2] = [".gitignore", ".gitattributes"];

/// The first line of a small file of git's own; never waits (a pipe).
fn first_line(path: &Path) -> Option<String> {
    let mut open = std::fs::File::options();
    open.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    let file = open.open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = Vec::new();
    file.take(4096).read_to_end(&mut text).ok()?;
    let text = String::from_utf8(text).ok()?;
    Some(text.lines().next()?.to_string())
}

/// The folder that a file of git in `from` names, asked about with each one
/// on the way to it.
fn named_folder(from: &Path, to: &str, ask: &Ask, b: &mut Budget) -> Result<PathBuf, Halt> {
    let mut at = PathBuf::new();
    for part in from.join(to).components() {
        match part {
            Component::ParentDir => {
                at.pop();
            }
            Component::CurDir => {}
            part => at.push(part),
        }
    }
    // another computer may not answer, and nothing ends that wait
    if share(&at).is_some_and(|s| share(from) != Some(s)) {
        return Err(Halt::NotDownloaded);
    }
    let mut way: Vec<&Path> = at.ancestors().collect();
    while let Some(folder) = way.pop() {
        b.need(ask, folder)?;
    }
    Ok(at)
}

/// Where a Windows path is when it is not on a drive: a share of another
/// computer, or a device (which can name one too).
fn share(path: &Path) -> Option<String> {
    match path.components().next()? {
        Component::Prefix(p) => {
            let drive = matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_));
            (!drive).then(|| key(p.as_os_str()))
        }
        _ => None,
    }
}

/// What git reads besides the tracked files: its own folder and the rules in
/// `dir` (a path without links) and above. Loose objects are not asked about
/// (there may be thousands, each of them small).
pub fn check_repository(dir: &Path, ask: &Ask, b: &mut Budget) -> Result<(), Halt> {
    let mut found = None;
    for d in dir.ancestors() {
        // asked first: any other look at it could open it
        let dot = d.join(".git");
        b.need(ask, &dot)?;
        if std::fs::symlink_metadata(&dot).is_err() {
            continue;
        }
        if !dot.is_dir() {
            // a linked work tree or a submodule: a file names the folder
            let line = first_line(&dot).unwrap_or_default();
            let Some(to) = line.strip_prefix("gitdir: ") else {
                return Ok(());
            };
            found = Some((d, named_folder(d, to, ask, b)?));
            break;
        }
        // git passes over a folder that only has the name
        b.need(ask, &dot.join("HEAD"))?;
        if std::fs::symlink_metadata(dot.join("HEAD")).is_ok() {
            found = Some((d, dot));
            break;
        }
    }
    let Some((top, own)) = found else {
        return Ok(());
    };
    for name in ["HEAD", "config.worktree", "index", "commondir"] {
        b.need(ask, &own.join(name))?;
    }
    // a split index has its other part beside it
    for entry in std::fs::read_dir(&own).into_iter().flatten().flatten() {
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with("sharedindex.")
        {
            b.need(ask, &entry.path())?;
        }
    }
    let common = match first_line(&own.join("commondir")) {
        Some(to) => named_folder(&own, &to, ask, b)?,
        None => own.clone(),
    };
    for name in [
        "config",
        "packed-refs",
        "info",
        "info/exclude",
        "info/attributes",
        "objects",
        "objects/info",
        "objects/info/alternates",
        "objects/info/commit-graph",
        "objects/pack",
    ] {
        b.need(ask, &common.join(name))?;
    }
    for pack in std::fs::read_dir(common.join("objects/pack"))
        .into_iter()
        .flatten()
        .flatten()
    {
        b.need(ask, &pack.path())?;
    }
    // the branch, and the usual place of its upstream (ahead and behind)
    let head = first_line(&own.join("HEAD")).unwrap_or_default();
    let branch = head.strip_prefix("ref: refs/heads/").map(Path::new);
    let inside = |p: &&Path| p.components().all(|c| matches!(c, Component::Normal(_)));
    let branch = branch.filter(inside).unwrap_or(Path::new(""));
    for refs in ["refs/heads", "refs/remotes/origin"] {
        b.need_way(ask, &common, &Path::new(refs).join(branch))?;
    }
    for d in dir.ancestors() {
        for name in RULES {
            b.need(ask, &d.join(name))?;
        }
        if d == top {
            break;
        }
    }
    Ok(())
}

/// Asks about the tracked files below `dir`, by folder where that is quicker.
struct Tracked<'a> {
    dir: &'a Path,
    ask: &'a Ask,
    lists: HashMap<PathBuf, HashMap<String, Look>>,
}

impl Tracked<'_> {
    /// What `rel`, in a folder that is there, is.
    fn look(&mut self, rel: &Path, b: &mut Budget) -> Result<Look, Halt> {
        let (Some(listed), Some(folder), Some(name)) =
            (&self.ask.listed, rel.parent(), rel.file_name())
        else {
            let path = self.dir.join(rel);
            if !b.away(self.ask, &path)? {
                return Ok(Look::There);
            }
            return Ok(match std::fs::symlink_metadata(path) {
                Ok(md) if md.is_symlink() => Look::Link,
                Ok(md) if md.is_dir() => Look::AwayFolder,
                _ => Look::AwayFile,
            });
        };
        b.one_more()?;
        if !self.lists.contains_key(folder) {
            let list = listed(&self.dir.join(folder));
            self.lists.insert(folder.to_path_buf(), list);
        }
        let list = &self.lists[folder];
        let look = (!list.is_empty()).then(|| list.get(&key(name))).flatten();
        Ok(look.copied().unwrap_or(Look::There))
    }
}

/// The tracked files below `dir` that are not downloaded, of those that
/// `git ls-files -z` listed. Too many for a command line, a folder (git
/// lists one that is left out all the same) or a file of rules: an error.
pub fn tracked_away(
    dir: &Path,
    listed: &[u8],
    ask: &Ask,
    b: &mut Budget,
) -> Result<Vec<OsString>, Halt> {
    let names = || listed.split(|c| *c == 0).filter(|n| !n.is_empty());
    if names().count() > b.left {
        return Err(Halt::TooMany);
    }
    let mut tracked = Tracked {
        dir,
        ask,
        lists: HashMap::new(),
    };
    // each folder on the way, and whether git goes into it
    let mut folders: HashMap<PathBuf, bool> = HashMap::new();
    let mut away: Vec<OsString> = Vec::new();
    let mut units = 0;
    let mut last: &[u8] = b"";
    'names: for name in names() {
        // a conflict is listed once for each side
        if name == last {
            continue;
        }
        last = name;
        let text = crate::platform::os_from_bytes(name.to_vec());
        let rel = Path::new(&text);
        let mut above: Vec<&Path> = Vec::new();
        for folder in rel.ancestors().skip(1) {
            match folders.get(folder) {
                Some(true) => break,
                Some(false) => continue 'names,
                None if folder.as_os_str().is_empty() => break,
                None => above.push(folder),
            }
        }
        while let Some(folder) = above.pop() {
            let look = tracked.look(folder, b)?;
            if matches!(look, Look::AwayFile | Look::AwayFolder) {
                return Err(Halt::NotDownloaded);
            }
            folders.insert(folder.to_path_buf(), look == Look::There);
            if look == Look::Link {
                continue 'names;
            }
        }
        match tracked.look(rel, b)? {
            Look::There | Look::Link => continue,
            // a submodule: git opens it though it is left out
            Look::AwayFolder => return Err(Halt::NotDownloaded),
            Look::AwayFile => {}
        }
        // with room for the magic, the quotes, and a backslash for each
        // character that needs one
        units += 2 * text.to_string_lossy().encode_utf16().count() + 24;
        let rules = rel
            .file_name()
            .is_some_and(|n| RULES.iter().any(|r| n == *r));
        if rules || away.len() == MAX_LEFT_OUT || units > MAX_LEFT_OUT_UNITS {
            return Err(Halt::NotDownloaded);
        }
        away.push(text);
    }
    Ok(away)
}

/// `path`, taken as it is, left out of a git command run in its folder.
pub fn left_out_arg(path: &OsStr) -> OsString {
    let mut arg = OsString::from(":(exclude,literal)");
    arg.push(path);
    arg
}

/// What the panel says of a status without `n` files.
pub fn left_out_note(n: usize) -> Option<String> {
    (n > 0).then(|| crate::tr!("{n}개 제외", "{n} left out"))
}

/// What the panel says when git was not asked.
pub fn halt_note(why: Halt) -> Option<String> {
    let text = match why {
        Halt::NotDownloaded => {
            crate::i18n::t("git: 내려받지 않은 파일", "git: files not downloaded")
        }
        Halt::TooMany => crate::i18n::t("git: 확인할 파일이 많음", "git: too many files to check"),
        Halt::Stopped => return None,
    };
    Some(text.into())
}
