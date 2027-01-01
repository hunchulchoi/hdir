//! What a `quiet` or `screen` action leaves in the journal (docs/plugins.md
//! 3.5): one record of the run, and what the plugin wrote into the file named
//! by [`VAR`] before it ended.
//!
//! Nothing in that file is trusted. It is read once, without following a link
//! and never from anything but a regular file; hdir looks at every path
//! itself; and an identity, without which nothing is ever undone, is given
//! only to what is new since the run began and is no folder of the user,
//! of hdir or of the plugin. Never in a record: the command, its output, the
//! row, or what was typed.

use std::collections::HashSet;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use crate::journal::{self, By, Entry, FAILED, Item, OK, Op, PARTIAL, Place, Stored};
use crate::permdel::file_id;

/// The variable a `quiet` or `screen` action finds its report file in.
pub const VAR: &str = "HDIR_JOURNAL";
/// Bytes and lines of a report that are read.
pub const MAX_BYTES: usize = 1024 * 1024;
pub const MAX_LINES: usize = 1000;
/// Records one run may add beside its own.
pub const MAX_RECORDS: usize = 20;
/// Characters of a `did` line that are kept.
const MAX_TEXT: usize = 200;
/// The clock of a file system may lag behind.
const SLACK: Duration = Duration::from_secs(2);
/// How long the folders a plugin made are counted, all together.
const COUNT_LIMIT: Duration = Duration::from_secs(3);
/// The same after a run that was stopped: it may be hdir that ends.
const STOPPED_LIMIT: Duration = Duration::from_millis(300);
/// A typed value this short is a word like any other.
const HIDE_FROM: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    Made(PathBuf),
    Moved(PathBuf, PathBuf),
    Did(String),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub said: Vec<Said>,
    pub malformed: usize,
    /// Lines past what is read.
    pub over: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Ok,
    Failed(String),
    Stopped(String),
}

/// One run that was started.
#[derive(Debug, Clone)]
pub struct Run {
    pub name: String,
    pub title: String,
    pub action: String,
    pub end: End,
    pub since: SystemTime,
    /// When the command had ended.
    pub until: SystemTime,
    /// What was typed for the action: blotted out of `did` lines.
    pub hidden: Vec<String>,
}

/// What must never get an identity.
#[derive(Debug, Clone, Default)]
pub struct Keep {
    /// The home folder and those every user has in it.
    pub folders: Vec<PathBuf>,
    pub config: PathBuf,
    pub plugin: PathBuf,
}

/// The home folder, and those that every user has: nothing moves them.
pub fn folders_of_user() -> Vec<PathBuf> {
    [
        dirs::home_dir(),
        dirs::desktop_dir(),
        dirs::document_dir(),
        dirs::download_dir(),
        dirs::picture_dir(),
        dirs::audio_dir(),
        dirs::video_dir(),
        dirs::public_dir(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The folder of one run's report, for this user alone; both go when this
/// does.
#[derive(Debug)]
pub struct Report(crate::temp_copy::PrivateFile);

impl Report {
    /// `None`: it cannot be made, and the action runs without it.
    pub fn new() -> Option<Report> {
        let temp = std::path::absolute(std::env::temp_dir()).ok()?;
        crate::temp_copy::file("hdir-journal-", &temp, b"")
            .ok()
            .map(Report)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

/// A run that was started, and where its plugin tells of it.
#[derive(Debug)]
pub struct Started {
    pub run: Run,
    pub report: Option<Report>,
    pub keep: Keep,
}

impl Started {
    /// Read what was told, remove the file and write the records into the
    /// journal of `config`. The run's own comes first: to look at what it
    /// made may take long, and hdir may be about to end. Blocking; a failure
    /// to write says nothing.
    pub fn finish(self, config: &Path, keep_days: u32) {
        let said = self
            .report
            .as_ref()
            .map_or_else(Vec::new, |r| read(r.path()));
        let said = parse(&said);
        drop(self.report);
        let now = crate::clock::unix_secs(SystemTime::now());
        let add = |entry: &Entry| {
            let _ = journal::append(config, entry, keep_days, now);
        };
        let (own, files) = sorted(&self.run, said);
        add(&own);
        let until = Instant::now()
            + match &self.run.end {
                End::Stopped(_) => STOPPED_LIMIT,
                _ => COUNT_LIMIT,
            };
        if files.is_empty() {
            return;
        }
        let kept = Kept::of(&self.keep);
        for batch in files {
            add(&batch.looked_at(&self.run, &kept, until));
        }
    }
}

/// At most [`MAX_BYTES`] and one of the regular file at `path`; nothing of
/// anything else. Never waits for a writer.
pub fn read(path: &Path) -> Vec<u8> {
    let read = || -> io::Result<Vec<u8>> {
        let regular = |m: std::fs::Metadata| m.is_file() && !crate::cleanup::is_link(&m);
        if !regular(std::fs::symlink_metadata(path)?) {
            return Ok(Vec::new());
        }
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // (one put there since the look)
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        let mut bytes = Vec::new();
        if file.metadata()?.is_file() {
            file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    };
    read().unwrap_or_default()
}

/// An absolute path with no `..`, as its parts spell it (a `/` at the end
/// would follow a link). On Windows one of a drive: to look at `\\host\share`
/// would log in there.
fn path_of(text: &str) -> Option<PathBuf> {
    use std::path::Prefix::{Disk, VerbatimDisk};
    let path = Path::new(text);
    let bad = path.components().any(|c| match c {
        Component::ParentDir => true,
        Component::Prefix(p) => !matches!(p.kind(), Disk(_) | VerbatimDisk(_)),
        _ => false,
    });
    (path.is_absolute() && !bad).then(|| path.components().collect())
}

fn line_of(line: &str) -> Option<Said> {
    let (verb, rest) = line.split_once('\t')?;
    if verb == "did" {
        // (cleaned when it is kept)
        return (!rest.trim().is_empty()).then(|| Said::Did(rest.to_string()));
    }
    if rest.chars().any(|c| c.is_control() && c != '\t') {
        return None;
    }
    match (verb, rest.split('\t').collect::<Vec<_>>().as_slice()) {
        ("made", [path]) => path_of(path).map(Said::Made),
        ("moved", [from, to]) => Some(Said::Moved(path_of(from)?, path_of(to)?)),
        _ => None,
    }
}

pub fn parse(bytes: &[u8]) -> Parsed {
    let mut out = Parsed::default();
    let cut = bytes.len() > MAX_BYTES;
    let bytes = bytes.strip_prefix("\u{feff}".as_bytes()).unwrap_or(bytes);
    let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    // (the line that was cut, and how many after it nobody knows)
    if cut {
        lines.pop();
        out.over += 1;
    }
    let lines = lines
        .into_iter()
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l));
    for (n, line) in lines.filter(|l| !l.is_empty()).enumerate() {
        if n >= MAX_LINES {
            out.over += 1;
            continue;
        }
        match std::str::from_utf8(line).ok().and_then(line_of) {
            Some(said) => out.said.push(said),
            None => out.malformed += 1,
        }
    }
    out
}

/// The times of what is there: `changed` is the status change time, which FAT
/// has not on Windows, `born` the creation time, which not every file system
/// tells.
#[derive(Debug, Clone, Copy)]
pub struct Times {
    pub changed: Option<SystemTime>,
    pub born: Option<SystemTime>,
    pub modified: Option<SystemTime>,
}

/// Was it made (or, `moved`, moved) by a run from `since` to `until`?
/// `birth_follows`: a file that is given an older time gets that as its birth,
/// too (macOS).
pub fn fresh(
    moved: bool,
    dir: bool,
    at: Times,
    (since, until): (SystemTime, SystemTime),
    birth_follows: bool,
) -> bool {
    let Times {
        changed,
        born,
        modified,
    } = at;
    let since = since.checked_sub(SLACK).unwrap_or(since);
    let new = |at: Option<SystemTime>| at.is_some_and(|at| at >= since);
    // (the user may have written to it since)
    if changed.or(modified).is_some_and(|at| at > until) {
        return false;
    }
    if moved {
        // a rename leaves the time of the last write. A write sets both to the
        // same, and so does what is put into a folder: that one was there
        return match changed {
            Some(_) => new(changed) && changed != modified,
            None => new(born),
        };
    }
    // a folder changes with each thing put in it: only its birth says that
    // it is new
    if dir {
        return new(born) && (changed.is_none() || new(changed));
    }
    match changed {
        // (an old file that was added to or renamed is changed, too. A time
        // that was given, as a download's, has whole seconds; that of a file
        // written at once has not)
        Some(_) => {
            let given = || birth_follows && born == modified && whole_secs(modified);
            new(changed) && (born.is_none() || new(born) || given())
        }
        None => match born {
            Some(_) => new(born),
            None => new(modified),
        },
    }
}

fn whole_secs(at: Option<SystemTime>) -> bool {
    at.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .is_some_and(|d| d.subsec_nanos() == 0)
}

fn changed_at(path: &Path, meta: &std::fs::Metadata) -> Option<SystemTime> {
    let (secs, nanos) = crate::platform::change_time_at(path, meta)?;
    let since = Duration::new(u64::try_from(secs).ok()?, u32::try_from(nanos).ok()?);
    SystemTime::UNIX_EPOCH.checked_add(since)
}

/// [`Keep`] by identity, looked up once for all items of a run.
struct Kept {
    /// hdir's folder and the plugin's.
    own: HashSet<(u64, u64)>,
    /// These, those of the user, and all above them.
    above: HashSet<(u64, u64)>,
}

fn id_of(path: &Path, follow: bool) -> Option<(u64, u64)> {
    file_id(path, follow).ok().map(|id| (id.0, id.1))
}

impl Kept {
    fn of(keep: &Keep) -> Kept {
        let own = [&keep.config, &keep.plugin];
        let above = own.into_iter().chain(&keep.folders).flat_map(|p| {
            let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            let ids = real.ancestors().filter_map(|p| id_of(p, true));
            ids.collect::<Vec<_>>()
        });
        Kept {
            above: above.collect(),
            own: own.into_iter().filter_map(|p| id_of(p, true)).collect(),
        }
    }

    /// Is `dir` hdir's folder or the plugin's, or in one of them, by whatever
    /// way it is reached? Nothing in them gets an identity, nor what would go
    /// back there.
    fn has(&self, dir: &Path) -> bool {
        // (of a folder that is gone, the one it was in)
        let real = dir.ancestors().find_map(|p| std::fs::canonicalize(p).ok());
        real.is_none_or(|p| {
            let mut ids = p.ancestors().filter_map(|p| id_of(p, true));
            ids.any(|id| self.own.contains(&id))
        })
    }

    /// Is `path` a root, or one of the kept folders or above one?
    fn is(&self, path: &Path) -> bool {
        let id = id_of(path, false);
        path.parent().is_none() || id.is_none_or(|id| self.above.contains(&id))
    }
}

/// Give `item` the identity of what is at `to`, if it may have one; `from` is
/// where it was moved from.
fn identify(
    item: &mut Item,
    (from, to): (Option<&Path>, &Path),
    run: &Run,
    kept: &Kept,
    until: Instant,
) {
    let Ok(meta) = std::fs::symlink_metadata(to) else {
        return;
    };
    let new = fresh(
        from.is_some(),
        meta.is_dir(),
        Times {
            changed: changed_at(to, &meta),
            born: meta.created().ok(),
            modified: meta.modified().ok(),
        },
        (run.since, run.until),
        cfg!(target_os = "macos"),
    );
    if !new || kept.is(to) {
        return;
    }
    match from {
        None => journal::count_at(item, to, &|| Instant::now() >= until),
        // (what is still where it was did not move)
        Some(from) if std::fs::symlink_metadata(from).is_ok() => {}
        Some(_) => journal::look_at(item, to),
    }
}

/// `text` as it is kept: nothing typed, no secret that is known by its shape,
/// one harmless line.
fn kept_text(text: &str, hidden: &[String]) -> String {
    let mut text = text.to_string();
    let mut hidden: Vec<&String> = hidden
        .iter()
        .filter(|v| v.chars().count() >= HIDE_FROM)
        .collect();
    // (one may be the beginning of another)
    hidden.sort_by_key(|v| std::cmp::Reverse(v.len()));
    for value in hidden {
        text = text.replace(value.as_str(), "***");
    }
    let text = crate::failure_log::mask(&text);
    let text = crate::compare_view::sanitize(&text.replace(['\r', '\n', '\t'], " "));
    text.trim().chars().take(MAX_TEXT).collect()
}

fn entry_of(op: Op, run: &Run) -> Entry {
    let mut entry = Entry::new(op);
    entry.by = Some(By {
        name: run.name.clone(),
        title: Stored::of(&run.title),
    });
    entry
}

fn folder_of(path: &Path) -> Option<(&Path, &std::ffi::OsStr)> {
    Some((path.parent()?, path.file_name()?))
}

/// The items of one verb and one pair of folders: a record of its own.
struct Batch {
    from: Option<PathBuf>,
    dir: PathBuf,
    entry: Entry,
    /// Where each item was, and where it is.
    at: Vec<(Option<PathBuf>, PathBuf)>,
}

impl Batch {
    fn new(from: Option<PathBuf>, dir: &Path, run: &Run) -> Batch {
        let mut entry = entry_of(if from.is_some() { Op::Move } else { Op::Copy }, run);
        entry.src = Some(match &from {
            Some(from) => Place::new(None, from),
            None => Place {
                kind: "plugin".into(),
                host: Some(run.name.clone()),
                dir: Stored::of(dir),
            },
        });
        entry.dst = Some(Place::new(None, dir));
        // (whether it replaced something, only the plugin knows)
        entry.knows_replaced = false;
        Batch {
            from,
            dir: dir.to_path_buf(),
            entry,
            at: Vec::new(),
        }
    }

    /// Its record, after a look at each item. Blocking.
    fn looked_at(mut self, run: &Run, kept: &Kept, until: Instant) -> Entry {
        let mut dirs = std::iter::once(&self.dir).chain(&self.from);
        if !dirs.any(|dir| kept.has(dir)) {
            for (item, (from, to)) in self.entry.items.iter_mut().zip(&self.at) {
                identify(item, (from.as_deref(), to), run, kept, until);
            }
        }
        self.entry.cap();
        self.entry
    }
}

/// The record of the run itself, and what it made and moved. Looks at no file.
fn sorted(run: &Run, said: Parsed) -> (Entry, Vec<Batch>) {
    let (result, reason) = match &run.end {
        End::Ok => (OK, None),
        End::Failed(why) => (FAILED, Some(why.clone())),
        End::Stopped(why) => (PARTIAL, Some(why.clone())),
    };
    let mut own = entry_of(Op::Plugin, run);
    own.malformed = said.malformed;
    own.items_truncated = said.over;
    let mut action = Item::new(&run.action, None);
    (action.result, action.reason) = (result.to_string(), reason);
    action.no_undo = action.did();
    own.items.push(action);
    let mut files: Vec<Batch> = Vec::new();
    let mut seen = HashSet::new();
    for line in said.said {
        let (from, to) = match line {
            Said::Did(text) => {
                let text = kept_text(&text, &run.hidden);
                if !text.is_empty() {
                    let mut item = Item::new(text, None);
                    item.no_undo = true;
                    own.items.push(item);
                }
                continue;
            }
            Said::Made(path) => (None, path),
            Said::Moved(from, to) => (Some(from), to),
        };
        if !seen.insert((from.clone(), to.clone())) {
            continue;
        }
        let was = from.as_deref().map(folder_of);
        let (Some((dir, name)), None | Some(Some(_))) = (folder_of(&to), was) else {
            own.malformed += 1;
            continue;
        };
        let was = was.flatten();
        let from_dir = was.map(|(dir, _)| dir.to_path_buf());
        let at = files
            .iter()
            .position(|b| b.from == from_dir && b.dir == dir);
        let at = match at {
            Some(at) => at,
            None if files.len() == MAX_RECORDS => {
                own.items_truncated += 1;
                continue;
            }
            None => {
                files.push(Batch::new(from_dir, dir, run));
                files.len() - 1
            }
        };
        // (named as it was; `to` where its name changed)
        let first = was.map_or(name, |(_, was)| was);
        let mut item = Item::new(first, None);
        item.to = (first != name).then(|| Stored::of(name));
        files[at].entry.items.push(item);
        files[at].at.push((from, to));
    }
    own.cap();
    (own, files)
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
