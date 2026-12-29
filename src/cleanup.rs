//! What could be cleaned up in a folder (the Downloads folder), in groups.
//! The engine only reports: it never deletes, moves or changes anything.
//! It looks at the folder's direct children and never follows a symlink.

use crate::coalesce;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use unicode_normalization::UnicodeNormalization;

use crate::archive::{self, Index, MAC_EXTRA, NodeKind, is_mac_attributes, sole_top_folder};
use crate::archive_io;
use crate::checksum::Sha256;
use crate::cloud::{ListedEntry, is_not_downloaded};
use crate::i18n::t;
use crate::permdel::{FileId, file_id};
use crate::platform::ChangeTime;

/// Days after which a file counts as old, unless told otherwise.
pub const DEFAULT_OLD_DAYS: u32 = 90;

/// An unfinished download changed within this may still be running.
const RUNNING: Duration = Duration::from_secs(24 * 60 * 60);
const DAY: u64 = 24 * 60 * 60;
/// Read first, so that most different files are told apart cheaply.
const PREFIX: u64 = 64 * 1024;
const CHUNK: usize = 64 * 1024;
const REPORT_EVERY: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub old_days: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            old_days: DEFAULT_OLD_DAYS,
        }
    }
}

/// The groups, in the order an item is matched against them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Unfinished,
    Duplicate,
    Extracted,
    Installer,
    Old,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    Unfinished,
    /// The same content as `kept`, which is not a candidate.
    Duplicate {
        kept: PathBuf,
    },
    /// An archive whose files are all in the folder of its name beside it,
    /// by name and size.
    Extracted {
        folder: PathBuf,
    },
    Installer,
    Old {
        days: u64,
    },
}

impl Reason {
    pub fn kind(&self) -> Kind {
        match self {
            Reason::Unfinished => Kind::Unfinished,
            Reason::Duplicate { .. } => Kind::Duplicate,
            Reason::Extracted { .. } => Kind::Extracted,
            Reason::Installer => Kind::Installer,
            Reason::Old { .. } => Kind::Old,
        }
    }

    /// One line that says why, without control characters.
    pub fn text(&self) -> String {
        let name = |p: &Path| {
            let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
            crate::dialog::clean(&name)
        };
        match self {
            Reason::Unfinished => t(
                "끝나지 않은 다운로드 (하루 넘게 변화 없음)",
                "Unfinished download (unchanged for a day)",
            )
            .into(),
            Reason::Duplicate { kept } => {
                format!("{} {}", t("같은 내용, 남길 파일:", "Same as"), name(kept))
            }
            Reason::Extracted { folder } => format!(
                "{} {} ({})",
                t("압축 안의 파일이 모두 있음:", "All its files are in"),
                name(folder),
                t(
                    "이름·크기만 확인, 내용은 비교 안 함",
                    "names and sizes checked, not the content"
                ),
            ),
            Reason::Installer => t("설치 파일", "Installer").into(),
            Reason::Old { days } => format!(
                "{days}{}",
                t("일 동안 수정 안 함", " days without a change")
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    /// `None`: not known (a folder).
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub reason: Reason,
    /// The content is in the cloud only: deleting frees little here and
    /// deletes the cloud copy too.
    pub cloud_only: bool,
    /// What [`recheck`] compares against.
    seen: Stamp,
    /// For a duplicate, or an unfinished download with an identical copy
    /// that stays: that copy, what it was, and the SHA-256 both had.
    kept: Option<Kept>,
}

impl Candidate {
    /// A folder, when the scan looked at it.
    pub fn is_dir(&self) -> bool {
        self.seen.is_dir
    }
}

/// The copy of a candidate that is not offered.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Kept {
    path: PathBuf,
    seen: Stamp,
    hash: Hash,
}

/// Which file a path was, and in what state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    id: Option<FileId>,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    /// Taken from the listing of a marked entry, whose id is not asked for.
    cloud: bool,
}

#[derive(Debug, Clone)]
pub struct Group {
    pub kind: Kind,
    pub items: Vec<Candidate>,
    /// Sum of the known sizes.
    pub total_size: u64,
    /// Items whose size is not in the sum.
    pub unknown_sizes: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    /// Only groups with something in them, in [`Kind`] order.
    pub groups: Vec<Group>,
    /// Files left out of the duplicates because they could not be read or
    /// changed while being read, and archives not checked against their
    /// folder (past the scan's limits, or their parser failed).
    pub skipped: usize,
    /// Files left out of the duplicates because reading them would download
    /// them.
    pub cloud_only: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// The folder [`Scan::spawn_in`] found; `None`: there is none.
    Folder(Option<PathBuf>),
    Listed {
        entries: usize,
    },
    Hashing {
        path: PathBuf,
        read: u64,
        size: u64,
    },
}

const PARTIAL: &[&str] = &[
    ".crdownload",
    ".part",
    ".partial",
    ".download",
    ".opdownload",
    ".aria2",
    ".!qb",
    ".!ut",
    ".bc!",
];
/// A data file beside `<name><suffix>` belongs to that download.
const COMPANIONS: &[&str] = &[".aria2", ".part"];
const ARCHIVES: &[&str] = &[
    ".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".tar", ".zip", ".7z", ".egg", ".rar",
];
const INSTALLERS: &[&str] = &[
    ".dmg",
    ".pkg",
    ".msi",
    ".exe",
    ".deb",
    ".rpm",
    ".appimage",
    ".msix",
];

/// Windows `FILE_ATTRIBUTE_HIDDEN` and `SYSTEM` (desktop.ini).
#[cfg(any(windows, test))]
fn hidden_attributes(attributes: u32) -> bool {
    attributes & (0x2 | 0x4) != 0
}

/// The signature of [`list_archive`].
type Lister<'a> = dyn Fn(&Path, archive::Kind, &dyn Fn() -> bool) -> Result<Index, String> + 'a;

/// The signature of [`holds`].
type Comparer<'a> = dyn Fn(&Index, &Path, &dyn Fn() -> bool) -> bool + 'a;

type Listed<'a> = &'a dyn Fn(&Path) -> Option<ListedEntry>;

/// How the scan asks about and opens a file, so a test can answer itself.
struct Access<'a> {
    /// [`is_not_downloaded`] of the metadata of a path.
    cloud: &'a dyn Fn(&Path, &fs::Metadata) -> bool,
    /// What the folder's listing tells of a marked entry, asked before
    /// anything looks at the entry itself ([`listed_away`]).
    ///
    /// [`listed_away`]: crate::cloud::listed_away
    listed: Listed<'a>,
    /// Asking a marked entry's id opens it (Windows).
    id_opens: bool,
    open: &'a dyn Fn(&Path) -> io::Result<Option<fs::File>>,
    /// [`list_archive`].
    index: &'a Lister<'a>,
    /// [`file_id`], `None` when it cannot be asked.
    id: &'a dyn Fn(&Path) -> Option<FileId>,
    /// [`holds`].
    compare: &'a Comparer<'a>,
    /// [`TOTAL_LIST_TIME`] and [`TOTAL_LISTED`].
    time: Duration,
    entries: usize,
}

impl Access<'static> {
    fn real() -> Self {
        Access {
            cloud: &|_, md| is_not_downloaded(md),
            listed: &crate::cloud::listed_away,
            id_opens: cfg!(windows),
            open: &crate::platform::open_source,
            index: &list_archive,
            compare: &holds,
            id: &|p| file_id(p, false).ok(),
            time: TOTAL_LIST_TIME,
            entries: TOTAL_LISTED,
        }
    }
}

/// Most entries of an archive compared with a folder, and most time taken to
/// list it.
const MAX_LISTED: usize = 10_000;
const LIST_TIME: Duration = Duration::from_secs(2);
/// The same for all the archives of one scan together.
const TOTAL_LIST_TIME: Duration = Duration::from_secs(20);
const TOTAL_LISTED: usize = 200_000;

fn list_archive(
    path: &Path,
    kind: archive::Kind,
    stop: &dyn Fn() -> bool,
) -> Result<Index, String> {
    archive_io::read_index_until(path, kind, cfg!(windows), MAX_LISTED, stop)
}

/// Windows `FILE_ATTRIBUTE_REPARSE_POINT`: a junction, a link or another
/// stand-in.
#[cfg(any(windows, test))]
fn reparse_attributes(attributes: u32) -> bool {
    attributes & 0x400 != 0
}

pub(crate) fn is_link(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        reparse_attributes(md.file_attributes())
    }
    #[cfg(not(windows))]
    {
        md.is_symlink()
    }
}

/// The suffix of `list` (lower case) that `name` ends with, whatever the case.
fn suffix_of(name: &[u8], list: &[&'static str]) -> Option<&'static str> {
    list.iter().copied().find(|s| {
        name.len() > s.len() && name[name.len() - s.len()..].eq_ignore_ascii_case(s.as_bytes())
    })
}

/// One direct child, as it was listed.
struct Entry {
    path: PathBuf,
    name: OsString,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
    /// `None`: could not be asked.
    id: Option<FileId>,
    /// The file has other names (Unix; elsewhere only names in this folder
    /// are seen).
    linked: bool,
    cloud: bool,
}

impl Entry {
    fn stamp(&self) -> Stamp {
        Stamp {
            id: self.id,
            is_dir: self.is_dir,
            len: self.len,
            modified: self.modified,
            cloud: self.cloud,
        }
    }
}

fn has_other_names(md: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.is_file() && md.nlink() > 1
    }
    #[cfg(not(unix))]
    {
        let _ = md;
        false
    }
}

fn hidden(name: &OsStr, md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if hidden_attributes(md.file_attributes()) {
            return true;
        }
    }
    let _ = md;
    name.as_encoded_bytes().starts_with(b".")
}

/// The age at `now`; a time unknown or in the future counts as new.
fn age(now: SystemTime, modified: Option<SystemTime>) -> Duration {
    modified
        .and_then(|m| now.duration_since(m).ok())
        .unwrap_or_default()
}

/// How deep, and through how many entries, a download folder is looked into.
const MAX_DEPTH: usize = 32;
const MAX_WALK: usize = 10_000;

/// The newest modification time of a folder and all that is in it. `None`:
/// not all of it could be looked at (unreadable, beyond the bounds, or
/// cancelled).
fn newest_within(dir: &Path, cancel: &AtomicBool) -> Option<SystemTime> {
    newest_within_bounds(dir, cancel, MAX_DEPTH, MAX_WALK, &is_link, &|_, md| {
        is_not_downloaded(md)
    })
}

/// [`newest_within`]; what `link` says is a link is counted and not entered.
fn newest_within_bounds(
    dir: &Path,
    cancel: &AtomicBool,
    depth: usize,
    entries: usize,
    link: &dyn Fn(&fs::Metadata) -> bool,
    away: &dyn Fn(&Path, &fs::Metadata) -> bool,
) -> Option<SystemTime> {
    let mut newest = fs::symlink_metadata(dir).ok()?.modified().ok()?;
    let mut todo = vec![(dir.to_path_buf(), 0)];
    let mut seen = 0;
    while let Some((d, at)) = todo.pop() {
        for e in fs::read_dir(d).ok()? {
            seen += 1;
            if seen > entries || cancel.load(Ordering::Relaxed) {
                return None;
            }
            let e = e.ok()?;
            let md = e.metadata().ok()?;
            newest = newest.max(md.modified().ok()?);
            if md.is_dir() && !link(&md) {
                // reading it would download it
                if at >= depth || away(&e.path(), &md) {
                    return None;
                }
                todo.push((e.path(), at + 1));
            }
        }
    }
    Some(newest)
}

/// The direct children that could be candidates.
fn list(root: &Path, cancel: &AtomicBool, access: &Access) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for e in fs::read_dir(root)? {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let e = e?;
        // gone or unreadable since the listing: nothing to offer. The entry's
        // own metadata is for the cloud mark: Windows tells `RECALL_ON_OPEN`
        // only there. Its size and time may lag (NTFS), so they are asked
        // of the file, unless that is in the cloud. Neither follows a link.
        let Ok(listed) = e.metadata() else {
            continue;
        };
        let cloud = (access.cloud)(&e.path(), &listed);
        let md = if cloud {
            listed
        } else {
            match fs::symlink_metadata(e.path()) {
                Ok(md) => md,
                Err(_) => continue,
            }
        };
        let name = e.file_name();
        if hidden(&name, &md) || !(md.is_file() || md.is_dir()) {
            continue;
        }
        let is_dir = md.is_dir();
        // a folder that is not downloaded is not read: its time is not known
        let modified = if cloud && is_dir && suffix_of(name.as_encoded_bytes(), PARTIAL).is_some() {
            None
        } else if is_dir && suffix_of(name.as_encoded_bytes(), PARTIAL).is_some() {
            newest_within(&e.path(), cancel)
        } else {
            md.modified().ok()
        };
        out.push(Entry {
            id: (!(cloud && access.id_opens))
                .then(|| (access.id)(&e.path()))
                .flatten(),
            linked: has_other_names(&md),
            cloud,
            path: e.path(),
            name,
            is_dir,
            len: md.len(),
            modified,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    // where the system counts no names (Windows), those seen here
    let mut names: HashMap<(u64, u64), usize> = HashMap::new();
    for FileId(dev, ino) in out.iter().filter(|e| !e.is_dir).filter_map(|e| e.id) {
        *names.entry((dev, ino)).or_default() += 1;
    }
    for e in &mut out {
        e.linked |= !e.is_dir && e.id.is_some_and(|FileId(d, i)| names[&(d, i)] > 1);
    }
    Ok(out)
}

/// The folder of the archive's stem beside it, and its format, for the
/// formats that can be listed without unpacking.
fn folder_beside(path: &Path, access: &Access) -> Option<(archive::Kind, PathBuf)> {
    let name = path.file_name()?;
    let kind = archive::kind_of(&name.to_string_lossy())?;
    // one volume of a set is not the archive: deleting it breaks the rest
    if archive::volume_of(&name.to_string_lossy()).is_some() {
        return None;
    }
    let suffix = suffix_of(name.as_encoded_bytes(), ARCHIVES)?;
    let stem = crate::platform::os_bytes(name);
    let stem = stem[..stem.len() - suffix.len()].to_vec();
    let folder = path.with_file_name(crate::platform::os_from_bytes(stem));
    // a marked folder is neither looked at nor listed
    if (access.listed)(&folder).is_some() {
        return None;
    }
    // the file system matches the name (case, normal form)
    let md = fs::symlink_metadata(&folder).ok()?;
    (md.is_dir() && !(access.cloud)(&folder, &md)).then_some((kind, folder))
}

/// What is left of a scan's limits for listing archives.
struct Budget {
    time: Duration,
    entries: usize,
    /// Archives not checked: past the limits, or their parser panicked.
    skipped: usize,
}

impl Budget {
    fn of(access: &Access) -> Self {
        Budget {
            time: access.time,
            entries: access.entries,
            skipped: 0,
        }
    }
}

/// Whether every regular file the archive lists is in the folder beside it,
/// with its size. Contents are not compared.
fn unpacked_beside(
    path: &Path,
    cancel: &AtomicBool,
    access: &Access,
    budget: &mut Budget,
) -> Option<PathBuf> {
    let (kind, folder) = folder_beside(path, access)?;
    // a cloud-only archive is not opened: asked right before
    if (access.listed)(path).is_some() || (access.cloud)(path, &fs::symlink_metadata(path).ok()?) {
        return None;
    }
    if budget.time.is_zero() || budget.entries == 0 {
        budget.skipped += 1;
        return None;
    }
    let allowed = LIST_TIME.min(budget.time);
    let started = Instant::now();
    let stop = || cancel.load(Ordering::Relaxed) || started.elapsed() > allowed;
    // a parser that panics on one archive costs that archive only
    let looked = catch_unwind(AssertUnwindSafe(|| {
        // the parser's panic is its own; one in the comparison is a bug of
        // ours and is noted like any other
        let listed = crate::term::quiet_panic(|| (access.index)(path, kind, &stop));
        let index = listed.ok();
        let seen = index.as_ref().map_or(0, |i| i.seen);
        let holds = index.is_some_and(|i| (access.compare)(&i, &folder, &stop));
        (seen, holds)
    }));
    let spent = started.elapsed();
    let Ok((seen, holds)) = looked else {
        budget.time = budget.time.saturating_sub(spent);
        budget.skipped += 1;
        return None;
    };
    // the one that goes past what is left is not offered either
    let past = seen > budget.entries || spent > budget.time;
    budget.time = budget.time.saturating_sub(spent);
    budget.entries = budget.entries.saturating_sub(seen);
    if past {
        budget.skipped += 1;
        return None;
    }
    holds.then_some(folder)
}

/// Whether the listing tells all of the archive and `folder` has its files.
fn holds(index: &Index, folder: &Path, stop: &dyn Fn() -> bool) -> bool {
    if index.truncated || index.lost || index.unsafe_skipped > 0 {
        return false;
    }
    let away = |_: &Path, md: &fs::Metadata| is_not_downloaded(md);
    if tree_in(
        index,
        Vec::new(),
        folder,
        stop,
        &away,
        &crate::cloud::listed_away,
    ) {
        return true;
    }
    // one top folder of the same name, unpacked as the folder itself
    let (Some(name), Some(stem)) = (sole_top_folder(index), folder.file_name()) else {
        return false;
    };
    name.nfc().eq(stem.to_string_lossy().nfc())
        && tree_in(
            index,
            vec![name.to_string()],
            folder,
            stop,
            &away,
            &crate::cloud::listed_away,
        )
}

/// Whether the files under `from` in the archive are all in `folder`, at
/// least one of them. Links on disk are not followed.
fn tree_in(
    index: &Index,
    from: Vec<String>,
    folder: &Path,
    stop: &dyn Fn() -> bool,
    away: &dyn Fn(&Path, &fs::Metadata) -> bool,
    listed: Listed,
) -> bool {
    let mut files = 0;
    let mut todo = vec![(from, folder.to_path_buf(), true)];
    while let Some((inner, dir, there)) = todo.pop() {
        let Some(children) = index.children(&inner) else {
            return false;
        };
        for (name, node) in children {
            if stop() {
                return false;
            }
            if name == ".DS_Store"
                || (inner.is_empty() && name == MAC_EXTRA)
                || is_mac_attributes(name, children)
            {
                continue;
            }
            let path = dir.join(name);
            // What a marked entry is, is told by the listing alone: its size
            // counts, a folder is not listed, nothing looks at it itself
            let marked = there.then(|| listed(&path)).flatten();
            if marked.is_some_and(|e| e.dir) {
                return false;
            }
            let md = (there && marked.is_none())
                .then(|| fs::symlink_metadata(&path).ok())
                .flatten();
            if md.as_ref().is_some_and(|md| md.is_dir() && away(&path, md)) {
                return false;
            }
            match node.kind {
                NodeKind::File => {
                    let size = marked
                        .map(|e| e.size)
                        .or_else(|| md.filter(|md| md.is_file()).map(|md| md.len()));
                    if size != Some(node.size) {
                        return false;
                    }
                    files += 1;
                }
                NodeKind::Dir => {
                    let mut below = inner.clone();
                    below.push(name.clone());
                    todo.push((below, path, md.is_some_and(|md| md.is_dir())));
                }
                NodeKind::Link => {}
            }
        }
    }
    files > 0
}

fn is_partial(e: &Entry) -> bool {
    suffix_of(e.name.as_encoded_bytes(), PARTIAL).is_some()
}

fn classify(
    e: &Entry,
    now: SystemTime,
    options: &Options,
    cancel: &AtomicBool,
    access: &Access,
    budget: &mut Budget,
) -> Option<Reason> {
    let name = e.name.as_encoded_bytes();
    let age = age(now, e.modified);
    // whatever the name: curl and wget write under the final one
    if age < RUNNING {
        return None;
    }
    if is_partial(e) {
        return Some(Reason::Unfinished);
    }
    if e.is_dir {
        return None;
    }
    if !e.cloud
        && let Some(folder) = unpacked_beside(&e.path, cancel, access, budget)
    {
        return Some(Reason::Extracted { folder });
    }
    if suffix_of(name, INSTALLERS).is_some() {
        return Some(Reason::Installer);
    }
    let old = u64::from(options.old_days) * DAY;
    (age.as_secs() >= old).then_some(Reason::Old {
        days: age.as_secs() / DAY,
    })
}

/// Names of the files another, still running, download is writing to.
fn busy_names(entries: &[Entry], now: SystemTime) -> HashSet<OsString> {
    entries
        .iter()
        .filter(|e| age(now, e.modified) < RUNNING)
        .filter_map(|e| {
            let name = e.name.as_encoded_bytes();
            let suffix = suffix_of(name, COMPANIONS)?;
            let stem = name[..name.len() - suffix.len()].to_vec();
            Some(crate::platform::os_from_bytes(stem))
        })
        .collect()
}

/// `name` without its extension, `.tar.gz` and the like counted as one.
fn stem_of(name: &str) -> &str {
    let cut = suffix_of(name.as_bytes(), ARCHIVES)
        .map(|s| name.len() - s.len())
        .or_else(|| name.rfind('.').filter(|&i| i > 0));
    &name[..cut.unwrap_or(name.len())]
}

/// Whether the name says it is a copy: "a (1)", "a 2", "a - Copy", "a copy",
/// "a 복사본".
fn copy_marked(name: &OsStr) -> bool {
    let name: String = name.to_string_lossy().nfc().collect();
    let stem = stem_of(&name).to_lowercase();
    let number = |n: &str| (1..=3).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit());
    let bracketed = stem
        .strip_suffix(')')
        .and_then(|s| s.rsplit_once('('))
        .is_some_and(|(_, n)| number(n));
    let numbered = stem
        .rsplit_once(' ')
        .is_some_and(|(_, n)| number(n) && n != "0" && n != "1");
    bracketed || numbered || stem.ends_with(" copy") || stem.ends_with("복사본")
}

type Hash = [u8; 32];

/// Whether the open file is still what was listed.
fn as_listed(f: &fs::File, e: &Stamp) -> io::Result<bool> {
    let md = f.metadata()?;
    Ok(md.is_file() && md.len() == e.len && md.modified().ok() == e.modified)
}

/// What came of hashing one file.
enum Digest {
    Done(Hash),
    /// Not opened: its content went to the cloud since the listing.
    Cloud,
    Cancelled,
}

/// SHA-256 of the first `limit` bytes. An error when the file cannot be read
/// or is not the one listed, before or after.
fn digest(
    path: &Path,
    seen: &Stamp,
    limit: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    access: &Access,
) -> io::Result<Digest> {
    let changed = || io::Error::other("changed while being read");
    // asked again right before the open
    if (access.listed)(path).is_some() || (access.cloud)(path, &fs::symlink_metadata(path)?) {
        return Ok(Digest::Cloud);
    }
    let mut f = (access.open)(path)?.ok_or_else(changed)?;
    let (dev, ino) = crate::platform::handle_key(&f)?;
    if seen.id != Some(FileId(dev, ino)) || !as_listed(&f, seen)? {
        return Err(changed());
    }
    let size = seen.len.min(limit);
    let mut sha = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut read = 0u64;
    while read < size {
        if cancel.load(Ordering::Relaxed) {
            return Ok(Digest::Cancelled);
        }
        let want = (size - read).min(CHUNK as u64) as usize;
        let n = match f.read(&mut buf[..want]) {
            Ok(0) => return Err(changed()),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        sha.update(&buf[..n]);
        read += n as u64;
        progress(Progress::Hashing {
            path: path.to_path_buf(),
            read,
            size,
        });
    }
    if !as_listed(&f, seen)? {
        return Err(changed());
    }
    Ok(Digest::Done(sha.finalize()))
}

/// Files that could not be compared after all.
#[derive(Default)]
struct LeftOut {
    /// Unreadable, or changed while being read.
    skipped: usize,
    /// Gone to the cloud since the listing.
    cloud: HashSet<PathBuf>,
    /// Every file of the two above.
    failed: HashSet<PathBuf>,
}

/// Split `files` by the hash of their first `limit` bytes; what cannot be
/// hashed goes to `left`. Only sets of two or more come back.
/// `None`: cancelled.
fn by_hash<'a>(
    files: &[&'a Entry],
    limit: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    left: &mut LeftOut,
    access: &Access,
) -> Option<Vec<(Hash, Vec<&'a Entry>)>> {
    let mut sets: BTreeMap<Hash, Vec<&Entry>> = BTreeMap::new();
    for &e in files {
        match digest(&e.path, &e.stamp(), limit, cancel, progress, access) {
            Ok(Digest::Done(h)) => sets.entry(h).or_default().push(e),
            Ok(Digest::Cloud) => {
                left.cloud.insert(e.path.clone());
                left.failed.insert(e.path.clone());
            }
            Ok(Digest::Cancelled) => return None,
            Err(_) => {
                left.skipped += 1;
                left.failed.insert(e.path.clone());
            }
        }
    }
    Some(sets.into_iter().filter(|(_, s)| s.len() > 1).collect())
}

#[derive(Default)]
struct Duplicates {
    /// The extra copies, with the file kept for each.
    extra: HashMap<PathBuf, Kept>,
    /// The same for unfinished copies, which are offered as that.
    partial: HashMap<PathBuf, Kept>,
    /// Every name of a kept file.
    kept: HashSet<PathBuf>,
    /// Files a same-size file could not be compared with: any of them may be
    /// its copy, so none is offered in any group.
    held: HashSet<PathBuf>,
    left: LeftOut,
}

impl Duplicates {
    /// A file that is no longer what was listed is not offered, and holds
    /// back the files of its size then and of its size now.
    fn hold_changed(
        &mut self,
        files: &[&Entry],
        sizes: &BTreeMap<u64, Vec<&Entry>>,
        id_opens: bool,
    ) {
        // what may not be looked at was never read: nothing to hold back
        for &e in files.iter().filter(|e| !(e.cloud && id_opens)) {
            let now = fs::symlink_metadata(&e.path).ok();
            if now.as_ref().is_some_and(|md| {
                md.is_file() && md.len() == e.len && md.modified().ok() == e.modified
            }) {
                continue;
            }
            self.held.insert(e.path.clone());
            let new_size = now.map(|md| md.len()).filter(|&len| len != e.len);
            for size in [Some(e.len), new_size].into_iter().flatten() {
                if let Some(same_size) = sizes.get(&size) {
                    self.hold(same_size, &[e]);
                }
            }
        }
    }

    fn hold(&mut self, same_size: &[&Entry], unknown: &[&Entry]) {
        for e in same_size {
            if unknown
                .iter()
                .any(|u| u.path != e.path && (u.id.is_none() || u.id != e.id))
            {
                self.held.insert(e.path.clone());
            }
        }
    }
}

/// Which of the same files to keep, the least first: a finished one with the
/// plainest name, then the oldest. Of unfinished ones only, the newest: a
/// browser may leave the whole of it under such a name.
fn keep_order(a: &Entry, b: &Entry) -> std::cmp::Ordering {
    let unfinished = is_partial(a);
    unfinished
        .cmp(&is_partial(b))
        .then_with(|| {
            if unfinished {
                b.modified.cmp(&a.modified)
            } else {
                let of = |e: &Entry| (copy_marked(&e.name), e.modified.is_none(), e.modified);
                of(a).cmp(&of(b))
            }
        })
        .then_with(|| a.name.cmp(&b.name))
}

/// The exact duplicates among `files` (all the folder's regular files that
/// are not empty); only the `comparable` ones are read. `None`: cancelled.
fn duplicates(
    files: &[&Entry],
    comparable: &dyn Fn(&Entry) -> bool,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    access: &Access,
) -> Option<Duplicates> {
    let mut out = Duplicates::default();
    let mut sizes: BTreeMap<u64, Vec<&Entry>> = BTreeMap::new();
    for &e in files {
        sizes.entry(e.len).or_default().push(e);
    }
    for (&size, same_size) in &sizes {
        if same_size.len() < 2 {
            continue;
        }
        out.left.skipped += same_size
            .iter()
            .filter(|e| e.id.is_none() && !e.cloud)
            .count();
        let unknown: Vec<&Entry> = same_size
            .iter()
            .copied()
            .filter(|e| !comparable(e))
            .collect();
        // nothing here could be offered as a copy: no need to read
        if !unknown.is_empty() {
            out.hold(same_size, &unknown);
            continue;
        }
        // one name of each file: hard links are one file
        let mut names: HashMap<(u64, u64), Vec<&Entry>> = HashMap::new();
        let mut ones: Vec<&Entry> = Vec::new();
        for &e in same_size {
            let Some(FileId(dev, ino)) = e.id else {
                continue;
            };
            let of_file = names.entry((dev, ino)).or_default();
            if of_file.is_empty() {
                ones.push(e);
            }
            of_file.push(e);
        }
        if ones.len() < 2 {
            continue;
        }
        let left = &mut out.left;
        let mut sets = by_hash(&ones, PREFIX, cancel, progress, left, access)?;
        if size > PREFIX {
            let mut whole = Vec::new();
            for (_, set) in sets {
                whole.extend(by_hash(&set, size, cancel, progress, left, access)?);
            }
            sets = whole;
        }
        let failed: Vec<&Entry> = same_size
            .iter()
            .copied()
            .filter(|e| out.left.failed.contains(&e.path))
            .collect();
        if !failed.is_empty() {
            out.hold(same_size, &failed);
            continue;
        }
        for (hash, set) in sets {
            let all: Vec<&Entry> = set
                .iter()
                .filter_map(|e| e.id)
                .flat_map(|FileId(dev, ino)| names[&(dev, ino)].iter().copied())
                .collect();
            let Some(&keep) = all.iter().min_by(|a, b| keep_order(a, b)) else {
                continue;
            };
            // deleting one of several names frees nothing; an unfinished
            // one is offered as that
            let extra = all.iter().filter(|e| e.id != keep.id && !e.linked);
            for e in extra {
                let kept = Kept {
                    path: keep.path.clone(),
                    seen: keep.stamp(),
                    hash,
                };
                let map = if is_partial(e) {
                    &mut out.partial
                } else {
                    &mut out.extra
                };
                map.insert(e.path.clone(), kept);
            }
            out.kept.extend(
                all.iter()
                    .filter(|e| e.id == keep.id)
                    .map(|e| e.path.clone()),
            );
        }
    }
    out.hold_changed(files, &sizes, access.id_opens);
    Some(out)
}

fn group(found: Vec<Candidate>) -> Vec<Group> {
    let mut by_kind: BTreeMap<Kind, Vec<Candidate>> = BTreeMap::new();
    for c in found {
        by_kind.entry(c.reason.kind()).or_default().push(c);
    }
    by_kind
        .into_iter()
        .map(|(kind, items)| Group {
            kind,
            total_size: items
                .iter()
                .filter_map(|c| c.size)
                .fold(0, u64::saturating_add),
            unknown_sizes: items.iter().filter(|c| c.size.is_none()).count(),
            items,
        })
        .collect()
}

/// Why a candidate should no longer be deleted as listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stale {
    Gone,
    /// Another file, another kind, or written since.
    Changed,
    KeptGone,
    KeptChanged,
    /// The folder no longer holds everything the archive lists.
    FolderGone,
    /// Reading it now would download it.
    CloudOnly,
    Cancelled,
}

impl Stale {
    pub fn text(&self) -> &'static str {
        match self {
            Stale::Gone => t("이미 없음", "already gone"),
            Stale::Changed => t("그 뒤에 바뀜", "changed since"),
            Stale::KeptGone => t("남길 파일이 없음", "the kept file is gone"),
            Stale::KeptChanged => t("남길 파일이 바뀜", "the kept file changed"),
            Stale::FolderGone => t("푼 폴더가 달라짐", "the unpacked folder differs"),
            Stale::CloudOnly => t("클라우드에만 있음", "only in the cloud"),
            Stale::Cancelled => t("취소함", "cancelled"),
        }
    }
}

/// The state of `path` now. `newest`: the time of a folder is that of the
/// newest thing in it, as the listing took it.
fn stamp_of(path: &Path, newest: bool) -> io::Result<Stamp> {
    let md = fs::symlink_metadata(path)?;
    // a link or a special file put there is no file and no folder
    if !(md.is_file() || md.is_dir()) {
        return Err(io::Error::other("not a file or folder"));
    }
    Ok(Stamp {
        id: Some(file_id(path, false)?),
        is_dir: md.is_dir(),
        len: md.len(),
        modified: if md.is_dir() && newest {
            newest_within(path, &AtomicBool::new(false))
        } else {
            md.modified().ok()
        },
        cloud: false,
    })
}

/// [`platform::change_time`](crate::platform::change_time) of `path` itself.
fn change_time(path: &Path) -> Option<ChangeTime> {
    crate::platform::change_time(&fs::symlink_metadata(path).ok()?)
}

/// [`unchanged`] for what was in the cloud at the scan. Where asking an id
/// opens the entry, only the listing of a still marked one is compared, and
/// one downloaded since is not taken for the same. Elsewhere nothing opens it:
/// its id is compared too. A folder is not read for its time.
fn cloud_unchanged(
    path: &Path,
    seen: &Stamp,
    gone: Stale,
    changed: Stale,
    access: &Access,
) -> Result<(), Stale> {
    let failed = |e: io::Error| {
        if e.kind() == io::ErrorKind::NotFound {
            gone
        } else {
            changed
        }
    };
    let now = if access.id_opens {
        // not confirmed by the listing (downloaded since, gone, or the
        // listing failed): not looked at, and not deleted
        let Some(e) = (access.listed)(path) else {
            return Err(changed);
        };
        Stamp {
            id: None,
            is_dir: e.dir,
            len: e.size,
            modified: e.modified,
            cloud: true,
        }
    } else {
        let md = fs::symlink_metadata(path).map_err(failed)?;
        let id = (access.id)(path);
        if !(md.is_file() || md.is_dir()) || id.is_none() {
            return Err(changed);
        }
        Stamp {
            id,
            is_dir: md.is_dir(),
            len: md.len(),
            modified: md.modified().ok(),
            cloud: true,
        }
    };
    // an unfinished folder's time was not looked for
    let modified = seen.modified.and(now.modified);
    if (Stamp { modified, ..now }) == *seen {
        Ok(())
    } else {
        Err(changed)
    }
}

fn unchanged(
    path: &Path,
    seen: &Stamp,
    gone: Stale,
    changed: Stale,
    access: &Access,
) -> Result<(), Stale> {
    if seen.cloud {
        return cloud_unchanged(path, seen, gone, changed, access);
    }
    // gone to the cloud since: a look at it could download it
    if (access.listed)(path).is_some() {
        return Err(changed);
    }
    match stamp_of(path, seen.is_dir) {
        Ok(now) if now == *seen => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(gone),
        _ => Err(changed),
    }
}

/// Ask again, just before deleting `c`, whether it is still what was listed:
/// the same file of the same size and time. A duplicate (or an unfinished
/// download with an identical copy) and its kept file are read again and must
/// both still have the hash of the scan; an extracted
/// archive is compared with its folder again. It reads files, so call it off
/// the UI thread.
pub fn recheck(c: &Candidate, cancel: &AtomicBool) -> Result<(), Stale> {
    recheck_with(c, cancel, &Access::real())
}

fn recheck_with(c: &Candidate, cancel: &AtomicBool, access: &Access) -> Result<(), Stale> {
    Rechecker::default().recheck_with(c, cancel, access)
}

/// [`recheck`] for the items of one delete run, one after another: a kept file
/// is hashed once, and afterwards taken for the same while its file id, size,
/// time and [change time](change_time) are those from before that read. Where
/// there is no change time (Windows) it is hashed for every item. Not for a
/// later run.
#[derive(Default)]
pub struct Rechecker {
    kept: HashMap<PathBuf, (Stamp, ChangeTime, Hash)>,
}

impl Rechecker {
    pub fn recheck(&mut self, c: &Candidate, cancel: &AtomicBool) -> Result<(), Stale> {
        self.recheck_with(c, cancel, &Access::real())
    }

    fn recheck_with(
        &mut self,
        c: &Candidate,
        cancel: &AtomicBool,
        access: &Access,
    ) -> Result<(), Stale> {
        let result = self.steps(c, cancel, access);
        // whatever a step made of being cut short
        if cancel.load(Ordering::Relaxed) {
            return Err(Stale::Cancelled);
        }
        result
    }

    fn steps(&mut self, c: &Candidate, cancel: &AtomicBool, access: &Access) -> Result<(), Stale> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Stale::Cancelled);
        }
        unchanged(&c.path, &c.seen, Stale::Gone, Stale::Changed, access)?;
        if let Some(kept) = &c.kept {
            return self.same_copy(c, kept, cancel, access);
        }
        match &c.reason {
            // never without the copy to compare with
            Reason::Duplicate { .. } => Err(Stale::KeptChanged),
            Reason::Extracted { folder } => {
                if (access.listed)(&c.path).is_some()
                    || fs::symlink_metadata(&c.path).is_ok_and(|md| (access.cloud)(&c.path, &md))
                {
                    return Err(Stale::CloudOnly);
                }
                match unpacked_beside(&c.path, cancel, access, &mut Budget::of(access)) {
                    Some(now) if now == *folder => Ok(()),
                    _ => Err(Stale::FolderGone),
                }
            }
            _ => Ok(()),
        }
    }

    /// Read `c` and its kept copy again: both must still have the hash.
    fn same_copy(
        &mut self,
        c: &Candidate,
        kept: &Kept,
        cancel: &AtomicBool,
        access: &Access,
    ) -> Result<(), Stale> {
        let (gone, changed) = (Stale::KeptGone, Stale::KeptChanged);
        unchanged(&kept.path, &kept.seen, gone, changed, access)?;
        let read = |path: &Path, seen: &Stamp, gone, changed| match digest(
            path,
            seen,
            seen.len,
            cancel,
            &mut |_| {},
            access,
        ) {
            Ok(Digest::Done(now)) if now == kept.hash => Ok(()),
            Ok(Digest::Cloud) => Err(Stale::CloudOnly),
            Ok(Digest::Cancelled) => Err(Stale::Cancelled),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(gone),
            _ => Err(changed),
        };
        read(&c.path, &c.seen, Stale::Gone, Stale::Changed)?;
        // without a file id it cannot be told apart from another file
        let look = || {
            (access.id)(&kept.path)?;
            Some((
                stamp_of(&kept.path, false).ok()?,
                change_time(&kept.path)?,
                kept.hash,
            ))
        };
        let before = look();
        if before.is_some() && self.kept.get(&kept.path) == before.as_ref() {
            return Ok(());
        }
        self.kept.remove(&kept.path);
        read(&kept.path, &kept.seen, Stale::KeptGone, Stale::KeptChanged)?;
        // written while it was read: not remembered
        if let Some(before) = before
            && look() == Some(before)
        {
            self.kept.insert(kept.path.clone(), before);
        }
        Ok(())
    }
}

/// Look at `root`. `Ok(None)`: cancelled.
pub fn scan(
    root: &Path,
    now: SystemTime,
    options: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> io::Result<Option<Report>> {
    scan_with(root, now, options, cancel, progress, &Access::real())
}

fn scan_with(
    root: &Path,
    now: SystemTime,
    options: &Options,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    access: &Access,
) -> io::Result<Option<Report>> {
    let entries = list(root, cancel, access)?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    progress(Progress::Listed {
        entries: entries.len(),
    });
    let busy = busy_names(&entries, now);
    let offered: Vec<&Entry> = entries.iter().filter(|e| !busy.contains(&e.name)).collect();
    let files: Vec<&Entry> = entries.iter().filter(|e| !e.is_dir && e.len > 0).collect();
    // what may be read, to be offered as a copy or kept as the original
    let comparable = |e: &Entry| {
        !e.cloud && e.id.is_some() && !busy.contains(&e.name) && age(now, e.modified) >= RUNNING
    };
    let away = files
        .iter()
        .filter(|e| e.cloud && !busy.contains(&e.name))
        .count();
    let Some(dups) = duplicates(&files, &comparable, cancel, progress, access) else {
        return Ok(None);
    };
    let mut budget = Budget::of(access);
    let found = offered
        .into_iter()
        // deleting one of several names frees nothing
        .filter(|e| !e.linked && !dups.kept.contains(&e.path) && !dups.held.contains(&e.path))
        .filter_map(|e| {
            let (reason, kept) = match dups.extra.get(&e.path) {
                Some(k) => (
                    Reason::Duplicate {
                        kept: k.path.clone(),
                    },
                    Some(k.clone()),
                ),
                None => (
                    classify(e, now, options, cancel, access, &mut budget)?,
                    dups.partial.get(&e.path).cloned(),
                ),
            };
            Some(Candidate {
                path: e.path.clone(),
                size: (!e.is_dir).then_some(e.len),
                modified: e.modified,
                reason,
                cloud_only: e.cloud || dups.left.cloud.contains(&e.path),
                seen: e.stamp(),
                kept,
            })
        })
        .collect();
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    Ok(Some(Report {
        groups: group(found),
        skipped: dups.left.skipped + budget.skipped,
        cloud_only: away + dups.left.cloud.len(),
    }))
}

/// The Downloads folder, if there is one to look at.
pub fn downloads_dir() -> Option<PathBuf> {
    pick_downloads(dirs::download_dir(), dirs::home_dir(), Path::is_dir)
}

fn pick_downloads(
    system: Option<PathBuf>,
    home: Option<PathBuf>,
    is_dir: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    // the home folder itself is never offered for cleaning
    system
        .filter(|d| Some(d) != home.as_ref() && is_dir(d))
        .or_else(|| home.map(|h| h.join("Downloads")).filter(|d| is_dir(d)))
}

#[derive(Debug)]
pub enum Msg {
    Progress(Progress),
    Done(Report),
    Cancelled,
    /// The folder could not be read.
    Failed(String),
}

/// A scan on a worker thread. Dropping it cancels the scan.
pub struct Scan {
    pub rx: coalesce::Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

/// The channel a scan reports on: of each kind of progress only the newest
/// waits; how it ended is kept.
pub(crate) fn channel() -> (coalesce::Sender<Msg>, coalesce::Receiver<Msg>) {
    coalesce::channel(superseded)
}

fn superseded(msg: &Msg) -> Option<u64> {
    match msg {
        Msg::Progress(Progress::Hashing { .. }) => Some(0),
        Msg::Progress(Progress::Listed { .. }) => Some(1),
        Msg::Progress(Progress::Folder(_)) => Some(2),
        _ => None,
    }
}

impl Scan {
    pub fn spawn(root: PathBuf, now: SystemTime, options: Options) -> Self {
        Self::spawn_running(move |cancel, progress| scan(&root, now, &options, cancel, progress))
    }

    /// [`Scan::spawn`] of the folder `find` answers with, asked on the worker
    /// (the UI thread never waits for it). `Progress::Folder` tells it first;
    /// with no folder the scan ends at once as cancelled.
    pub fn spawn_in(
        find: impl FnOnce() -> Option<PathBuf> + Send + 'static,
        now: SystemTime,
        options: Options,
    ) -> Self {
        Self::spawn_running(move |cancel, progress| {
            let root = find();
            progress(Progress::Folder(root.clone()));
            match root {
                Some(root) => scan(&root, now, &options, cancel, progress),
                None => Ok(None),
            }
        })
    }

    /// [`Scan::spawn`] of any scan; a panic in it arrives as `Failed`.
    fn spawn_running(
        run: impl FnOnce(&AtomicBool, &mut dyn FnMut(Progress)) -> io::Result<Option<Report>>
        + Send
        + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancel);
        let failed = tx.clone();
        let spawned = std::thread::Builder::new()
            .name("hdir-cleanup".into())
            .spawn(move || {
                let mut sent: Option<Instant> = None;
                let mut progress = |p: Progress| {
                    // not a message for every chunk read
                    if matches!(p, Progress::Hashing { .. }) {
                        if sent.is_some_and(|s| s.elapsed() < REPORT_EVERY) {
                            return;
                        }
                        sent = Some(Instant::now());
                    }
                    // nobody listens any more: stop
                    if tx.send(Msg::Progress(p)).is_err() {
                        flag.store(true, Ordering::Relaxed);
                    }
                };
                let end = match catch_unwind(AssertUnwindSafe(|| run(&flag, &mut progress))) {
                    Ok(Ok(Some(report))) => Msg::Done(report),
                    Ok(Ok(None)) => Msg::Cancelled,
                    Ok(Err(e)) => Msg::Failed(e.to_string()),
                    Err(panic) => Msg::Failed(
                        panic
                            .downcast_ref::<&str>()
                            .map(|s| s.to_string())
                            .or_else(|| panic.downcast_ref::<String>().cloned())
                            .unwrap_or_else(|| "panic".into()),
                    ),
                };
                let _ = tx.send(end);
            });
        if let Err(e) = spawned {
            let _ = failed.send(Msg::Failed(e.to_string()));
        }
        Self { rx, cancel }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// A scan fed by hand, and a look at whether it was cancelled.
    #[cfg(test)]
    pub(crate) fn detached(rx: coalesce::Receiver<Msg>) -> (Self, Probe) {
        let cancel = Arc::new(AtomicBool::new(false));
        let probe = Probe(Arc::clone(&cancel));
        (Self { rx, cancel }, probe)
    }
}

#[cfg(test)]
pub(crate) struct Probe(Arc<AtomicBool>);

#[cfg(test)]
impl Probe {
    pub(crate) fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_nobody_reads_is_kept_as_the_newest_of_each_kind() {
        let (all_sent, sent) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let scan = Scan::spawn_running(move |_, progress| {
            for entries in 1..=10_000 {
                progress(Progress::Listed { entries });
            }
            all_sent.send(()).unwrap();
            let _ = held.recv();
            Ok(None)
        });
        sent.recv_timeout(std::time::Duration::from_secs(30))
            .unwrap();
        let got: Vec<Msg> = scan.rx.try_iter().collect();
        eprintln!("HDIR-356 cleanup messages waiting: {}", got.len());
        assert_eq!(got.len(), 1, "messages wait");
        assert!(matches!(
            got[..],
            [Msg::Progress(Progress::Listed { entries: 10_000 })]
        ));
        release.send(()).unwrap();
        assert!(matches!(
            scan.rx.recv_timeout(std::time::Duration::from_secs(30)),
            Ok(Msg::Cancelled)
        ));
    }

    const HOUR: u64 = 60 * 60;
    /// Long enough without a change to be offered at all.
    const SETTLED: u64 = 2 * DAY;

    fn now() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }

    fn ago(secs: u64) -> SystemTime {
        now() - Duration::from_secs(secs)
    }

    fn set_time(path: &Path, t: SystemTime) {
        if path.is_dir() {
            crate::platform::set_dir_modified(path, t).unwrap();
        } else {
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
    }

    fn file(dir: &Path, name: &str, data: &[u8], age: u64) -> PathBuf {
        let p = dir.join(name);
        fs::write(&p, data).unwrap();
        set_time(&p, ago(age));
        p
    }

    fn folder(dir: &Path, name: &str, age: u64) -> PathBuf {
        let p = dir.join(name);
        fs::create_dir(&p).unwrap();
        set_time(&p, ago(age));
        p
    }

    fn run(root: &Path) -> Report {
        let cancel = AtomicBool::new(false);
        scan(root, now(), &Options::default(), &cancel, &mut |_| {})
            .unwrap()
            .expect("not cancelled")
    }

    fn names(r: &Report, kind: Kind) -> Vec<String> {
        r.groups
            .iter()
            .filter(|g| g.kind == kind)
            .flat_map(|g| &g.items)
            .map(|c| c.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    fn all_names(r: &Report) -> Vec<String> {
        r.groups.iter().flat_map(|g| names(r, g.kind)).collect()
    }

    #[test]
    fn unfinished_downloads_only_after_a_day() {
        let t = tempfile::tempdir().unwrap();
        for (i, ext) in [
            "crdownload",
            "part",
            "partial",
            "DOWNLOAD",
            "opdownload",
            "aria2",
        ]
        .iter()
        .enumerate()
        {
            file(
                t.path(),
                &format!("a{i}.{ext}"),
                &vec![b'x'; i + 10],
                25 * HOUR,
            );
        }
        file(t.path(), "new.part", b"x", 23 * HOUR);
        file(t.path(), "new.dmg.crdownload", b"x", HOUR);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Unfinished).len(), 6);
        assert_eq!(all_names(&r).len(), 6);
    }

    #[test]
    fn safari_download_folder_has_unknown_size_and_looks_inside_for_its_age() {
        let t = tempfile::tempdir().unwrap();
        let old = folder(t.path(), "old.zip.download", 48 * HOUR);
        file(&old, "old.zip", b"abc", 48 * HOUR);
        set_time(&old, ago(48 * HOUR));
        // the folder's own time does not move while the file inside grows
        let busy = folder(t.path(), "busy.zip.download", 48 * HOUR);
        file(&busy, "busy.zip", b"abc", HOUR);
        set_time(&busy, ago(48 * HOUR));
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Unfinished), ["old.zip.download"]);
        let g = &r.groups[0];
        assert_eq!(g.items[0].size, None);
        assert_eq!((g.total_size, g.unknown_sizes), (0, 1));
    }

    #[test]
    fn data_file_of_a_running_download_is_left_alone() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "disc.dmg", b"x", 200 * DAY);
        file(t.path(), "disc.dmg.aria2", b"y", HOUR);
        file(t.path(), "tool.exe", b"", 200 * DAY);
        file(t.path(), "tool.exe.part", b"z", HOUR);
        assert!(all_names(&run(t.path())).is_empty());
    }

    #[test]
    fn installers_and_old_files_with_totals_and_order() {
        let t = tempfile::tempdir().unwrap();
        let exts = ["dmg", "PKG", "msi", "exe", "deb", "rpm", "AppImage", "msix"];
        for (i, ext) in exts.iter().enumerate() {
            file(t.path(), &format!("i{i}.{ext}"), &vec![1; i + 1], SETTLED);
        }
        file(t.path(), "old 한글 'q' name.txt", b"hello", 90 * DAY);
        file(t.path(), "young.txt", b"hello!!", 90 * DAY - 1);
        file(t.path(), "future.txt", b"a unique size here!!", 0);
        set_time(
            &t.path().join("future.txt"),
            now() + Duration::from_secs(DAY),
        );
        folder(t.path(), "old folder", 400 * DAY);
        folder(t.path(), "folder.dmg", 400 * DAY);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Installer).len(), 8);
        assert_eq!(names(&r, Kind::Old), ["old 한글 'q' name.txt"]);
        let kinds: Vec<Kind> = r.groups.iter().map(|g| g.kind).collect();
        assert_eq!(kinds, [Kind::Installer, Kind::Old]);
        assert_eq!(r.groups[0].total_size, 36);
        assert_eq!(r.groups[1].items[0].size, Some(5));
        assert_eq!(r.groups[1].items[0].modified, Some(ago(90 * DAY)));
        assert_eq!(r.groups[1].items[0].reason, Reason::Old { days: 90 });
    }

    /// Names Windows cannot make.
    #[cfg(unix)]
    #[test]
    fn names_with_quotes_and_newlines() {
        let t = tempfile::tempdir().unwrap();
        let name = "old \"q\" *?<>|:\\ \n.txt";
        file(t.path(), name, b"hello", 90 * DAY);
        assert_eq!(names(&run(t.path()), Kind::Old), [name]);
    }

    #[test]
    fn days_for_old_is_an_option() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.txt", b"a", 10 * DAY);
        let cancel = AtomicBool::new(false);
        let r = scan(
            t.path(),
            now(),
            &Options { old_days: 10 },
            &cancel,
            &mut |_| {},
        )
        .unwrap()
        .unwrap();
        assert_eq!(names(&r, Kind::Old), ["a.txt"]);
    }

    #[test]
    fn hidden_names_and_children_of_folders_are_skipped() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), ".hidden.dmg", b"x", 400 * DAY);
        let d = folder(t.path(), "sub", HOUR);
        file(&d, "deep.dmg", b"x", 400 * DAY);
        assert!(all_names(&run(t.path())).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_special_files_are_never_candidates() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let target = file(out.path(), "t.dmg", b"x", 400 * DAY);
        std::os::unix::fs::symlink(&target, t.path().join("l.dmg")).unwrap();
        std::os::unix::fs::symlink(out.path(), t.path().join("l.download")).unwrap();
        let fifo = t.path().join("pipe.part");
        let c = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(all_names(&run(t.path())).is_empty());
    }

    #[test]
    fn missing_folder_is_an_error_and_cancel_gives_nothing() {
        let t = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let o = Options::default();
        assert!(scan(&t.path().join("no"), now(), &o, &cancel, &mut |_| {}).is_err());
        cancel.store(true, Ordering::Relaxed);
        file(t.path(), "a.dmg", b"x", DAY);
        assert!(
            scan(t.path(), now(), &o, &cancel, &mut |_| {})
                .unwrap()
                .is_none()
        );
    }

    fn kept_of(c: &Candidate) -> String {
        match &c.reason {
            Reason::Duplicate { kept } => kept.file_name().unwrap().to_string_lossy().into(),
            other => panic!("{other:?}"),
        }
    }

    /// The kept name of a set of same files with these names and ages.
    fn keeper(files: &[(&str, u64)]) -> String {
        let t = tempfile::tempdir().unwrap();
        for (name, age) in files {
            file(t.path(), name, b"same content", *age);
        }
        let r = run(t.path());
        let dups = &r.groups.iter().find(|g| g.kind == Kind::Duplicate).unwrap();
        assert_eq!(dups.items.len(), files.len() - 1);
        let kept = kept_of(&dups.items[0]);
        assert!(dups.items.iter().all(|c| kept_of(c) == kept));
        assert!(!all_names(&r).contains(&kept));
        kept
    }

    #[test]
    fn keeps_the_name_without_a_copy_marker_over_an_older_copy() {
        for copy in [
            "a (1).pdf",
            "a(2).pdf",
            "a 2.pdf",
            "a - Copy.pdf",
            "a - Copy (3).pdf",
            "a - 복사본.pdf",
            "a 복사본.pdf",
            "a 복사본 2.pdf",
            // decomposed Hangul, as some macOS tools write it
            "a \u{1107}\u{1169}\u{11a8}\u{1109}\u{1161}\u{1107}\u{1169}\u{11ab}.pdf",
            "a copy.pdf",
            "a COPY 4.pdf",
            "a (1).tar.gz",
        ] {
            let plain = if copy.ends_with(".gz") {
                "a.tar.gz"
            } else {
                "a.pdf"
            };
            assert_eq!(
                keeper(&[(plain, SETTLED), (copy, 9 * DAY)]),
                plain,
                "{copy}"
            );
        }
    }

    #[test]
    fn then_the_oldest_then_the_name() {
        assert_eq!(keeper(&[("a.pdf", SETTLED), ("z.pdf", 9 * DAY)]), "z.pdf");
        assert_eq!(keeper(&[("c.pdf", SETTLED), ("b.pdf", SETTLED)]), "b.pdf");
        // a year is not a copy number
        assert_eq!(
            keeper(&[("r 2024.pdf", 9 * DAY), ("z.pdf", SETTLED)]),
            "r 2024.pdf"
        );
    }

    #[test]
    fn duplicates_need_the_same_content_and_a_size() {
        let t = tempfile::tempdir().unwrap();
        let mut a = vec![7u8; 200_000];
        file(t.path(), "a.bin", &a, SETTLED);
        // same size, same first 64 KiB, different at the end
        *a.last_mut().unwrap() = 8;
        file(t.path(), "b.bin", &a, SETTLED);
        file(t.path(), "c.bin", &a, 4 * DAY);
        file(t.path(), "d.bin", b"abc", SETTLED);
        file(t.path(), "e.bin", b"abd", SETTLED);
        file(t.path(), "z1", b"", SETTLED);
        file(t.path(), "z2", b"", SETTLED);
        let r = run(t.path());
        assert_eq!(all_names(&r), ["b.bin"]);
        assert_eq!(kept_of(&r.groups[0].items[0]), "c.bin");
        assert_eq!(r.groups[0].total_size, 200_000);
        assert_eq!(r.skipped, 0);
    }

    #[test]
    fn zero_byte_file_can_be_old() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "z1", b"", 100 * DAY);
        file(t.path(), "z2", b"", 100 * DAY);
        assert_eq!(names(&run(t.path()), Kind::Old), ["z1", "z2"]);
    }

    #[test]
    fn duplicate_comes_before_installer_and_old_and_the_kept_file_nowhere() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "app.dmg", b"disc", 100 * DAY);
        file(t.path(), "app (1).dmg", b"disc", 100 * DAY);
        file(t.path(), "n.txt", b"note", 100 * DAY);
        file(t.path(), "n 2.txt", b"note", 100 * DAY);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Duplicate), ["app (1).dmg", "n 2.txt"]);
        assert_eq!(all_names(&r).len(), 2);
    }

    #[test]
    fn unfinished_files_are_compared_like_any_other() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.part", b"same", 100 * DAY);
        file(t.path(), "a.txt", b"same", 100 * DAY);
        // the finished one is kept, the other is offered as unfinished
        let r = run(t.path());
        assert_eq!(all_names(&r), ["a.part"]);
        assert_eq!(names(&r, Kind::Unfinished), ["a.part"]);
        // one that may still be running holds both back
        file(t.path(), "b.part", b"same", HOUR);
        assert!(all_names(&run(t.path())).is_empty());
    }

    #[test]
    fn of_identical_unfinished_files_the_newest_stays() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.part", b"bytes", 100 * DAY);
        file(t.path(), "b.crdownload", b"bytes", 3 * DAY);
        file(t.path(), "c.part", b"bytes", 50 * DAY);
        // same size, other bytes: offered
        file(t.path(), "d.part", b"other", 100 * DAY);
        assert_eq!(all_names(&run(t.path())), ["a.part", "c.part", "d.part"]);
    }
    #[cfg(unix)]
    #[test]
    fn hard_links_are_not_duplicates() {
        let t = tempfile::tempdir().unwrap();
        let a = file(t.path(), "a.txt", b"one", 100 * DAY);
        fs::hard_link(&a, t.path().join("b.txt")).unwrap();
        let r = run(t.path());
        // deleting either frees nothing
        assert!(all_names(&r).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_name_frees_nothing_and_no_name_of_the_kept_file_is_offered() {
        let t = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        // the kept file has a second name in the folder
        let a = file(t.path(), "a.txt", b"one", 100 * DAY);
        fs::hard_link(&a, t.path().join("a (1).txt")).unwrap();
        file(t.path(), "copy.txt", b"one", SETTLED);
        // a copy with another name outside the folder
        file(t.path(), "k.txt", b"two!", 100 * DAY);
        let l = file(t.path(), "k (1).txt", b"two!", SETTLED);
        fs::hard_link(&l, out.path().join("elsewhere")).unwrap();
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Duplicate), ["copy.txt"]);
        assert_eq!(all_names(&r), ["copy.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_file_is_left_out_and_counted() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root may read it anyway");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a", b"same", SETTLED);
        file(t.path(), "b", b"same", SETTLED);
        let c = file(t.path(), "c", b"same", 9 * DAY);
        fs::set_permissions(&c, fs::Permissions::from_mode(0o0)).unwrap();
        let r = run(t.path());
        assert!(all_names(&r).is_empty());
        assert_eq!(r.skipped, 1);
    }

    #[test]
    fn file_changed_while_read_is_left_out_and_counted() {
        let t = tempfile::tempdir().unwrap();
        let data = vec![1u8; 300_000];
        file(t.path(), "a", &data, SETTLED);
        file(t.path(), "b", &data, SETTLED);
        let c = file(t.path(), "c", &data, 9 * DAY);
        let cancel = AtomicBool::new(false);
        let r = scan(t.path(), now(), &Options::default(), &cancel, &mut |p| {
            if matches!(&p, Progress::Hashing { path, .. } if path.ends_with("c")) {
                set_time(&c, ago(4 * DAY));
            }
        })
        .unwrap()
        .unwrap();
        assert!(all_names(&r).is_empty());
        assert_eq!(r.skipped, 1);
    }

    #[test]
    fn cancel_during_hashing() {
        let t = tempfile::tempdir().unwrap();
        let data = vec![1u8; 300_000];
        file(t.path(), "a", &data, SETTLED);
        file(t.path(), "b", &data, SETTLED);
        let cancel = AtomicBool::new(false);
        let mut events = 0;
        let r = scan(t.path(), now(), &Options::default(), &cancel, &mut |p| {
            if matches!(p, Progress::Hashing { .. }) {
                events += 1;
                cancel.store(true, Ordering::Relaxed);
            }
        })
        .unwrap();
        assert!(r.is_none());
        assert_eq!(events, 1);
    }

    #[test]
    fn odd_names() {
        let t = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let (a, b) = ("새 \"파일\" 'x'\n.txt", "새 \"파일\" 'x'\n (1).txt");
        #[cfg(windows)]
        let (a, b) = ("새 '파일'.txt", "새 '파일' (1).txt");
        file(t.path(), a, b"q", SETTLED);
        file(t.path(), b, b"q", SETTLED);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Duplicate), [b]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_names() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join(OsStr::from_bytes(b"\xff.dmg"));
        let b = t.path().join(OsStr::from_bytes(b"\xfe.dmg"));
        fs::write(&a, b"q").unwrap();
        fs::write(&b, b"q").unwrap();
        set_time(&a, ago(SETTLED));
        set_time(&b, ago(9 * DAY));
        let r = run(t.path());
        assert_eq!(r.groups[0].items[0].path, a);
        assert_eq!(r.groups[0].items[0].reason, Reason::Duplicate { kept: b });
    }

    fn filled(dir: &Path, name: &str) -> PathBuf {
        let p = folder(dir, name, SETTLED);
        fs::write(p.join("x"), b"x").unwrap();
        p
    }

    #[test]
    fn duplicate_before_extracted_before_old() {
        let t = tempfile::tempdir().unwrap();
        let inside: Files = &[("f", b"1")];
        pack(t.path(), "a.zip", inside, 100 * DAY);
        pack(t.path(), "a (1).zip", inside, 100 * DAY);
        unpacked(t.path(), "a", inside);
        unpacked(t.path(), "a (1)", inside);
        let other: Files = &[("g", b"22")];
        pack(t.path(), "b.zip", other, 100 * DAY);
        unpacked(t.path(), "b", other);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Duplicate), ["a (1).zip"]);
        assert_eq!(names(&r, Kind::Extracted), ["b.zip"]);
        assert_eq!(all_names(&r).len(), 2);
    }

    fn check(c: &Candidate) -> Result<(), Stale> {
        recheck(c, &AtomicBool::new(false))
    }

    fn only(r: &Report) -> Candidate {
        assert_eq!(all_names(r).len(), 1, "{r:?}");
        r.groups[0].items[0].clone()
    }

    #[test]
    fn recheck_passes_on_an_untouched_candidate_of_each_group() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "u.part", b"u", 100 * DAY);
        let d = folder(t.path(), "s.download", 100 * DAY);
        file(&d, "in", b"i", 100 * DAY);
        set_time(&d, ago(100 * DAY));
        file(t.path(), "k.txt", b"dup", SETTLED);
        file(t.path(), "k 2.txt", b"dup", SETTLED);
        pack(t.path(), "a.zip", &[("x", b"zipped")], SETTLED);
        unpacked(t.path(), "a", &[("x", b"zipped")]);
        file(t.path(), "i.dmg", b"inst", SETTLED);
        file(t.path(), "o.txt", b"ooooooo", 100 * DAY);
        let r = run(t.path());
        assert_eq!(all_names(&r).len(), 6);
        for c in r.groups.iter().flat_map(|g| &g.items) {
            assert_eq!(check(c), Ok(()), "{:?}", c.path);
        }
    }

    #[test]
    fn recheck_sees_a_candidate_that_changed_or_left() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "o.txt", b"old", 100 * DAY);
        let c = only(&run(t.path()));
        // same size, written since
        set_time(&p, ago(3 * DAY));
        assert_eq!(check(&c), Err(Stale::Changed));
        // same time, another size
        file(t.path(), "o.txt", b"older", 100 * DAY);
        assert_eq!(check(&c), Err(Stale::Changed));
        // same size and time, another file (kept alive so the id is not reused)
        fs::rename(&p, t.path().join("was")).unwrap();
        file(t.path(), "o.txt", b"old", 100 * DAY);
        assert_eq!(check(&c), Err(Stale::Changed));
        fs::remove_file(&p).unwrap();
        assert_eq!(check(&c), Err(Stale::Gone));
        fs::create_dir(&p).unwrap();
        assert_eq!(check(&c), Err(Stale::Changed));
    }

    #[cfg(unix)]
    #[test]
    fn recheck_does_not_follow_a_link_put_in_place() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "o.txt", b"old", 100 * DAY);
        let c = only(&run(t.path()));
        fs::rename(&p, t.path().join("was")).unwrap();
        std::os::unix::fs::symlink(t.path().join("was"), &p).unwrap();
        assert_eq!(check(&c), Err(Stale::Changed));
    }

    #[test]
    fn recheck_sees_a_download_folder_that_started_again() {
        let t = tempfile::tempdir().unwrap();
        let d = folder(t.path(), "s.download", 100 * DAY);
        let inner = file(&d, "in", b"i", 100 * DAY);
        set_time(&d, ago(100 * DAY));
        let c = only(&run(t.path()));
        set_time(&inner, ago(HOUR));
        assert_eq!(check(&c), Err(Stale::Changed));
    }

    #[test]
    fn recheck_needs_the_kept_file_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let k = file(t.path(), "k.txt", b"dup", SETTLED);
        file(t.path(), "k 2.txt", b"dup", SETTLED);
        let c = only(&run(t.path()));
        set_time(&k, ago(5 * DAY));
        assert_eq!(check(&c), Err(Stale::KeptChanged));
        fs::remove_file(&k).unwrap();
        assert_eq!(check(&c), Err(Stale::KeptGone));
        // the candidate itself became the kept name's file
        #[cfg(unix)]
        {
            fs::hard_link(&c.path, &k).unwrap();
            assert_eq!(check(&c), Err(Stale::KeptChanged));
        }
    }

    #[test]
    fn downloads_folder_choice() {
        let sys = PathBuf::from("/h/내려받기");
        let home = PathBuf::from("/h");
        let fallback = home.join("Downloads");
        let pick = |s: Option<&PathBuf>, there: &[&PathBuf]| {
            pick_downloads(s.cloned(), Some(home.clone()), |p| {
                there.iter().any(|t| *t == p)
            })
        };
        assert_eq!(pick(Some(&sys), &[&sys, &fallback]), Some(sys.clone()));
        assert_eq!(pick(None, &[&fallback]), Some(fallback.clone()));
        assert_eq!(pick(Some(&sys), &[&fallback]), Some(fallback.clone()));
        // XDG turns a user folder off by naming the home folder
        assert_eq!(pick(Some(&home), &[&home]), None);
        assert_eq!(pick(None, &[]), None);
        assert_eq!(pick_downloads(None, None, |_| true), None);
    }

    fn last(scan: &Scan) -> Msg {
        loop {
            match scan.rx.recv_timeout(Duration::from_secs(30)).unwrap() {
                Msg::Progress(_) => {}
                end => return end,
            }
        }
    }

    #[test]
    fn worker_sends_progress_and_the_report() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.dmg", b"x", SETTLED);
        let scan = Scan::spawn(t.path().into(), now(), Options::default());
        let first = scan.rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(
            first,
            Msg::Progress(Progress::Listed { entries: 1 })
        ));
        let Msg::Done(r) = last(&scan) else {
            panic!("no report")
        };
        assert_eq!(all_names(&r), ["a.dmg"]);
    }

    #[test]
    fn worker_says_why_it_failed() {
        let t = tempfile::tempdir().unwrap();
        let scan = Scan::spawn(t.path().join("no"), now(), Options::default());
        assert!(matches!(last(&scan), Msg::Failed(e) if !e.is_empty()));
    }

    #[test]
    fn hidden_and_system_attributes() {
        assert!(hidden_attributes(0x2));
        assert!(hidden_attributes(0x4));
        assert!(hidden_attributes(0x26));
        // READONLY, ARCHIVE, DIRECTORY, NORMAL
        assert!(!hidden_attributes(0x1 | 0x20 | 0x10 | 0x80));
    }

    /// Scan with the files named in `cloud` not being here, as told after
    /// `local` questions about each. Also the names of the files opened.
    fn run_cloud(root: &Path, cloud: &[&str], local: usize) -> (Report, Vec<String>) {
        let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
        let asked = std::cell::RefCell::new(std::collections::HashMap::new());
        let opened = std::cell::RefCell::new(Vec::new());
        let access = Access {
            id_opens: false,
            cloud: &|p, _| {
                let mut asked = asked.borrow_mut();
                let n = asked.entry(name(p)).or_insert(0);
                *n += 1;
                *n > local && cloud.contains(&name(p).as_str())
            },
            open: &|p| {
                opened.borrow_mut().push(name(p));
                crate::platform::open_source(p)
            },
            index: &|p, kind, stop| {
                opened.borrow_mut().push(name(p));
                list_archive(p, kind, stop)
            },
            ..Access::real()
        };
        let cancel = AtomicBool::new(false);
        let o = Options::default();
        let r = scan_with(root, now(), &o, &cancel, &mut |_| {}, &access)
            .unwrap()
            .unwrap();
        (r, opened.into_inner())
    }

    fn marked(r: &Report) -> Vec<(String, bool)> {
        r.groups
            .iter()
            .flat_map(|g| &g.items)
            .map(|c| {
                let name = c.path.file_name().unwrap().to_string_lossy();
                (name.into_owned(), c.cloud_only)
            })
            .collect()
    }

    #[test]
    fn cloud_only_file_is_never_opened_compared_or_kept() {
        let t = tempfile::tempdir().unwrap();
        // the one that would be kept: plainest and oldest
        file(t.path(), "a.txt", b"same", 100 * DAY);
        file(t.path(), "b (1).txt", b"same", SETTLED);
        file(t.path(), "b (2).txt", b"same", 4 * DAY);
        let (r, opened) = run_cloud(t.path(), &["a.txt"], 0);
        assert!(opened.is_empty(), "{opened:?}");
        // the local ones are not known to be its copies, so they stay
        assert_eq!(marked(&r), [("a.txt".into(), true)]);
        assert_eq!((r.cloud_only, r.skipped), (1, 0));
        // two that cannot be compared with each other: neither
        file(t.path(), "c.txt", b"same", 100 * DAY);
        let (r, _) = run_cloud(t.path(), &["a.txt", "c.txt"], 0);
        assert!(all_names(&r).is_empty());
        assert_eq!(r.cloud_only, 2);
    }

    #[test]
    fn cloud_only_is_marked_on_the_other_groups() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "u.part", b"u", 100 * DAY);
        file(t.path(), "i.dmg", b"inst", SETTLED);
        file(t.path(), "o.txt", b"old", 100 * DAY);
        let all = ["u.part", "i.dmg", "o.txt"];
        let (r, opened) = run_cloud(t.path(), &all, 0);
        assert!(opened.is_empty());
        assert_eq!(marked(&r), all.map(|n| (n.to_string(), true)));
        assert_eq!(r.cloud_only, 3);
        for c in r.groups.iter().flat_map(|g| &g.items) {
            assert_eq!(recheck_unix(c), Ok(()));
        }
    }

    fn recheck_unix(c: &Candidate) -> Result<(), Stale> {
        let access = Access {
            id_opens: false,
            ..Access::real()
        };
        recheck_with(c, &AtomicBool::new(false), &access)
    }

    #[test]
    fn file_evicted_after_the_listing_is_not_opened() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.txt", b"same", 100 * DAY);
        file(t.path(), "b.txt", b"same", SETTLED);
        file(t.path(), "c.txt", b"same", SETTLED);
        let (r, opened) = run_cloud(t.path(), &["a.txt"], 1);
        assert_eq!(opened, ["b.txt", "c.txt"]);
        assert_eq!(marked(&r), [("a.txt".into(), true)]);
        assert_eq!((r.cloud_only, r.skipped), (1, 0));
    }

    #[test]
    fn nothing_changed_within_a_day_is_offered_in_any_group() {
        let t = tempfile::tempdir().unwrap();
        // curl and wget write under the final name
        file(t.path(), "app.dmg", b"half", HOUR);
        file(t.path(), "x.zip", b"half!", 23 * HOUR);
        filled(t.path(), "x");
        file(t.path(), "new.txt", b"written", HOUR);
        let cancel = AtomicBool::new(false);
        let r = scan(
            t.path(),
            now(),
            &Options { old_days: 0 },
            &cancel,
            &mut |_| {},
        )
        .unwrap()
        .unwrap();
        assert!(all_names(&r).is_empty(), "{r:?}");
    }

    #[test]
    fn a_fresh_copy_holds_back_the_whole_set() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.exe", b"same", HOUR);
        file(t.path(), "a (1).exe", b"same", 100 * DAY);
        file(t.path(), "a (2).exe", b"same", 100 * DAY);
        assert!(all_names(&run(t.path())).is_empty());
        // and a fresh copy that would not be the kept one, too
        set_time(&t.path().join("a.exe"), ago(100 * DAY));
        set_time(&t.path().join("a (2).exe"), ago(HOUR));
        assert!(all_names(&run(t.path())).is_empty());
    }

    #[test]
    fn a_partial_or_busy_file_of_the_same_size_holds_back_its_peers() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.dmg", b"same", 100 * DAY);
        file(t.path(), "a.dmg.part", b"same", 100 * DAY);
        file(t.path(), "b.dmg.part", b"same", 100 * DAY);
        assert_eq!(all_names(&run(t.path())), ["a.dmg.part", "b.dmg.part"]);
        // a running one: neither the installer nor the unfinished ones
        file(t.path(), "c.part", b"diff", HOUR);
        assert!(all_names(&run(t.path())).is_empty());
    }
    #[test]
    fn more_unfinished_suffixes() {
        let t = tempfile::tempdir().unwrap();
        for n in ["a.!qB", "b.!ut", "c.bc!"] {
            file(t.path(), n, b"x", SETTLED);
        }
        file(t.path(), "d.tmp", b"x", SETTLED);
        assert_eq!(names(&run(t.path()), Kind::Unfinished).len(), 3);
    }

    #[test]
    fn reason_text_hides_nothing_in_a_name() {
        let text = Reason::Duplicate {
            kept: "/x/a\u{202e}b\u{200b}c\u{2066}d".into(),
        }
        .text();
        assert!(text.ends_with("a?b?c?d"), "{text}");
    }

    #[test]
    fn totals_do_not_overflow() {
        let c = |size| Candidate {
            path: "a".into(),
            size: Some(size),
            modified: None,
            reason: Reason::Installer,
            cloud_only: false,
            seen: Stamp {
                id: None,
                is_dir: false,
                len: size,
                modified: None,
                cloud: false,
            },
            kept: None,
        };
        assert_eq!(group(vec![c(u64::MAX), c(2)])[0].total_size, u64::MAX);
    }

    #[test]
    fn a_panic_on_the_worker_arrives_as_failed() {
        let scan = Scan::spawn_running(|_, _| panic!("boom in the scan"));
        let got = scan.rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(matches!(got, Msg::Failed(e) if e.contains("boom")));
    }

    fn scan_access(root: &Path, access: &Access, progress: &mut dyn FnMut(Progress)) -> Report {
        let cancel = AtomicBool::new(false);
        let o = Options::default();
        scan_with(root, now(), &o, &cancel, progress, access)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn size_changed_after_the_listing_holds_back_both_sizes() {
        let t = tempfile::tempdir().unwrap();
        let x = file(t.path(), "x.dmg", b"sixsix", 100 * DAY);
        file(t.path(), "y.dmg", b"four", 100 * DAY);
        file(t.path(), "z.dmg", b"SIXSIX", 100 * DAY);
        file(t.path(), "w.dmg", b"unrelated", 100 * DAY);
        // x becomes a copy of y, its old time kept
        let r = scan_access(t.path(), &Access::real(), &mut |p| {
            if matches!(p, Progress::Listed { .. }) {
                fs::write(&x, b"four").unwrap();
                set_time(&x, ago(100 * DAY));
            }
        });
        assert_eq!(all_names(&r), ["w.dmg"]);
    }

    #[test]
    fn archive_that_loses_entries_in_the_index_is_not_extracted() {
        // a file and a folder of one name, in both orders, and twice a name
        for inside in [
            &[("a", &b"1"[..]), ("a/x", b"22")][..],
            &[("a/x", b"22"), ("a", b"1")],
            &[("d/", b""), ("d", b"1"), ("k", b"22")],
        ] {
            let t = tempfile::tempdir().unwrap();
            pack(t.path(), "n.tar", inside, SETTLED);
            unpacked(t.path(), "n", &[("a/x", b"22"), ("k", b"22")]);
            let r = run(t.path());
            assert!(names(&r, Kind::Extracted).is_empty(), "{inside:?}");
        }
        let t = tempfile::tempdir().unwrap();
        pack(t.path(), "n.tar", &[("k", b"1"), ("k", b"22")], SETTLED);
        unpacked(t.path(), "n", &[("k", b"22")]);
        assert!(all_names(&run(t.path())).is_empty());
    }

    /// The zip reader itself keeps one of two entries of a name.
    #[test]
    fn zip_with_a_name_twice_is_not_extracted() {
        let t = tempfile::tempdir().unwrap();
        let zip = pack(t.path(), "n.zip", &[("k1", b"1"), ("k2", b"22")], SETTLED);
        let mut bytes = fs::read(&zip).unwrap();
        for at in 0..bytes.len() - 1 {
            if &bytes[at..at + 2] == b"k2" {
                bytes[at + 1] = b'1';
            }
        }
        fs::write(&zip, bytes).unwrap();
        set_time(&zip, ago(SETTLED));
        unpacked(t.path(), "n", &[("k1", b"22")]);
        assert!(all_names(&run(t.path())).is_empty());
    }

    #[test]
    fn tree_of_a_listing_is_bounded_while_read() {
        let t = tempfile::tempdir().unwrap();
        // two entries, seven items in the tree
        let deep: Files = &[("a/b/c/d/e/f", b"1"), ("g", b"2")];
        for n in ["x.zip", "y.tar", "z.tgz"] {
            let p = pack(t.path(), n, deep, SETTLED);
            let kind = archive::kind_of(n).unwrap();
            let list = |cap| archive_io::read_index_until(&p, kind, false, cap, &|| false).unwrap();
            assert!(!list(7).truncated, "{n}");
            assert!(list(6).truncated, "{n}");
            assert!(list(6).node_count() <= 6, "{n}");
        }
    }

    /// Three archives of two entries each with their folders, and how often
    /// they were listed under these limits.
    fn under_limits(time: Duration, entries: usize) -> (Report, usize) {
        let t = tempfile::tempdir().unwrap();
        for (i, n) in ["a", "b", "c"].iter().enumerate() {
            let data = vec![b'x'; i + 1];
            let inside: Files = &[("f", &data), ("g", &data)];
            pack(t.path(), &format!("{n}.tar.gz"), inside, SETTLED);
            unpacked(t.path(), n, inside);
        }
        let listed = std::cell::Cell::new(0);
        let access = Access {
            index: &|p, kind, stop| {
                listed.set(listed.get() + 1);
                list_archive(p, kind, stop)
            },
            time,
            entries,
            ..Access::real()
        };
        let r = scan_access(t.path(), &access, &mut |_| {});
        (r, listed.get())
    }

    #[test]
    fn all_archives_of_a_scan_share_one_limit() {
        let extracted = |r: &Report| names(r, Kind::Extracted).len();
        let (r, listed) = under_limits(TOTAL_LIST_TIME, TOTAL_LISTED);
        // each listed once
        assert_eq!((extracted(&r), r.skipped, listed), (3, 0, 3));
        let (r, listed) = under_limits(TOTAL_LIST_TIME, 3);
        assert_eq!((extracted(&r), r.skipped, listed), (1, 2, 2));
        let (r, listed) = under_limits(TOTAL_LIST_TIME, 4);
        assert_eq!((extracted(&r), r.skipped, listed), (2, 1, 2));
        let (r, listed) = under_limits(Duration::ZERO, TOTAL_LISTED);
        assert_eq!((extracted(&r), r.skipped, listed), (0, 3, 0));
    }

    #[test]
    fn a_panic_while_listing_an_archive_skips_that_archive() {
        let t = tempfile::tempdir().unwrap();
        for (n, data) in [("a", "1"), ("b", "22")] {
            let inside: Files = &[("f", data.as_bytes())];
            pack(t.path(), &format!("{n}.zip"), inside, SETTLED);
            unpacked(t.path(), n, inside);
        }
        let access = Access {
            index: &|p, kind, stop| {
                assert!(!p.ends_with("a.zip"), "bad archive");
                list_archive(p, kind, stop)
            },
            ..Access::real()
        };
        let r = scan_access(t.path(), &access, &mut |_| {});
        assert_eq!(names(&r, Kind::Extracted), ["b.zip"]);
        assert_eq!(r.skipped, 1);
    }

    /// A small deterministic generator (xorshift).
    struct Random(u64);

    impl Random {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    #[test]
    fn at_least_one_copy_of_every_content_is_never_offered() {
        // the same sizes, so that telling them apart takes reading; the big
        // two differ only past the first 64 KiB
        let mut big = vec![1u8; 70_000];
        let big_one = big.clone();
        big[69_999] = 2;
        let pool: [&[u8]; 6] = [b"aaaa", b"bbbb", b"cccccc", b"dddddd", &big_one, &big];
        let endings = [".txt", ".dmg", ".zip", " (1).exe", " copy.pdf", ".part", ""];
        let unfinished = [".part", ".crdownload"];
        for seed in 1..=600u64 {
            let mut random = Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let t = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            // sometimes nothing but unfinished files
            let all_unfinished = random.below(5) == 0;
            let mut told: Vec<(String, usize, usize)> = Vec::new();
            // by name: what happens to it
            let mut fate = std::collections::HashMap::new();
            let kinds = if random.below(2) == 0 { 2 } else { pool.len() };
            for i in 0..2 + random.below(5) {
                let ending = if all_unfinished {
                    unfinished[random.below(unfinished.len())]
                } else {
                    endings[random.below(endings.len())]
                };
                let name = format!("f{i}{ending}");
                let path = t.path().join(&name);
                let content = random.below(kinds);
                let what = random.below(14);
                match what {
                    // a second name of an earlier file
                    0 if !told.is_empty() => {
                        let other = &told[random.below(told.len())].0;
                        fs::hard_link(t.path().join(other), &path).unwrap();
                    }
                    _ => {
                        fs::write(&path, pool[content]).unwrap();
                        let age = [100 * DAY, SETTLED, 3 * DAY][random.below(3)];
                        set_time(&path, ago(if what == 1 { HOUR } else { age }));
                    }
                }
                if what == 2 {
                    fs::hard_link(&path, outside.path().join(&name)).unwrap();
                }
                fate.insert(name.clone(), (what, random.below(kinds)));
                told.push((name, content, what));
            }
            let name = |p: &Path| p.file_name().unwrap().to_string_lossy().into_owned();
            let what = |p: &Path| fate.get(&name(p)).copied().unwrap_or((99, 0));
            let access = Access {
                cloud: &|p, _| what(p).0 == 3,
                // no permissions: the failures happen as root and on Windows
                open: &|p| match what(p) {
                    (4, _) => Err(io::ErrorKind::PermissionDenied.into()),
                    (kind @ (5 | 6), into) => {
                        let opened = crate::platform::open_source(p);
                        // while being read: only the time, or the content
                        if kind == 6 {
                            fs::write(p, pool[into]).unwrap();
                        }
                        set_time(p, ago(4 * DAY));
                        opened
                    }
                    _ => crate::platform::open_source(p),
                },
                id: &|p| match what(p).0 {
                    7 => None,
                    _ => file_id(p, false).ok(),
                },
                ..Access::real()
            };
            let r = scan_access(t.path(), &access, &mut |_| {});
            let offered = all_names(&r);
            // what is on the disk now
            let mut copies: BTreeMap<Vec<u8>, Vec<&String>> = BTreeMap::new();
            for (n, ..) in &told {
                copies
                    .entry(fs::read(t.path().join(n)).unwrap())
                    .or_default()
                    .push(n);
            }
            for names in copies.values().filter(|n| n.len() > 1) {
                assert!(
                    names.iter().any(|n| !offered.contains(n)),
                    "seed {seed}: every copy is offered: {names:?} of {told:?}"
                );
            }
        }
    }
    type Files<'a> = &'a [(&'a str, &'a [u8])];

    /// An archive of the format the name says; a name ending in `/` is a
    /// folder.
    fn pack(dir: &Path, name: &str, files: Files, age: u64) -> PathBuf {
        use std::io::Write;
        let path = dir.join(name);
        let out = fs::File::create(&path).unwrap();
        if name.to_lowercase().ends_with(".zip") {
            let mut z = zip::ZipWriter::new(out);
            let options = zip::write::SimpleFileOptions::default();
            for (n, data) in files {
                if let Some(folder) = n.strip_suffix('/') {
                    z.add_directory(folder, options).unwrap();
                } else {
                    z.start_file(*n, options).unwrap();
                    z.write_all(data).unwrap();
                }
            }
            z.finish().unwrap();
        } else {
            let plain = name.ends_with(".tar");
            let mut bytes = Vec::new();
            let mut tar = tar::Builder::new(&mut bytes);
            for (n, data) in files {
                let mut h = tar::Header::new_gnu();
                h.set_size(data.len() as u64);
                h.set_mode(0o644);
                tar.append_data(&mut h, n, *data).unwrap();
            }
            tar.finish().unwrap();
            drop(tar);
            let mut out = out;
            if plain {
                out.write_all(&bytes).unwrap();
            } else {
                let level = flate2::Compression::default();
                let mut gz = flate2::write::GzEncoder::new(out, level);
                gz.write_all(&bytes).unwrap();
                gz.finish().unwrap();
            }
        }
        set_time(&path, ago(age));
        path
    }

    fn unpacked(dir: &Path, folder: &str, files: Files) -> PathBuf {
        let root = dir.join(folder);
        fs::create_dir_all(&root).unwrap();
        for (n, data) in files {
            let p = root.join(n);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
        root
    }

    /// Whether `a.zip` with `inside` counts as extracted into `a/` holding
    /// `there`.
    fn extracted(inside: Files, there: Files) -> bool {
        let t = tempfile::tempdir().unwrap();
        pack(t.path(), "a.zip", inside, SETTLED);
        unpacked(t.path(), "a", there);
        names(&run(t.path()), Kind::Extracted) == ["a.zip"]
    }

    #[test]
    fn extracted_means_every_file_is_there_with_its_size() {
        let inside: Files = &[("x", b"11"), ("d/y 한글", b"222"), ("empty/", b"")];
        let all: Files = &[("x", b"ab"), ("d/y 한글", b"cde"), ("empty/e", b"")];
        assert!(extracted(inside, all));
        // only names and sizes: more in the folder is fine
        assert!(extracted(&[("x", b"11")], all));
        assert!(!extracted(inside, &[("x", b"11")]));
        assert!(!extracted(inside, &[("x", b"1"), ("d/y 한글", b"222")]));
        assert!(!extracted(inside, &[("unrelated", b"11")]));
        // nothing to check proves nothing
        assert!(!extracted(&[], all));
        assert!(!extracted(&[("empty/", b"")], all));
    }

    #[test]
    fn extracted_with_one_top_folder_of_the_same_name() {
        let inside: Files = &[("a/x", b"11"), ("__MACOSX/a/._x", b"meta")];
        // as macOS unpacks it, and as `unzip -d a` does
        assert!(extracted(inside, &[("x", b"11")]));
        assert!(extracted(inside, &[("a/x", b"11")]));
        assert!(!extracted(inside, &[("b/x", b"11")]));
        // another top folder is not left out
        assert!(!extracted(&[("z/x", b"11")], &[("x", b"11")]));
    }

    /// What the `tar` of macOS writes: `._x` with the attributes of `x`.
    #[test]
    fn the_attribute_files_of_a_mac_tar_need_not_be_there() {
        let inside: Files = &[
            ("._a", b"attr"),
            ("a/", b""),
            ("a/._x", b"attr"),
            ("a/x", b"11"),
        ];
        assert!(extracted(inside, &[("x", b"11")]));
        assert!(extracted(inside, &[("a/x", b"11")]));
        assert!(!extracted(inside, &[("y", b"11")]));
        // without the file it belongs to it is a file like any other
        assert!(!extracted(
            &[("x", b"11"), ("._y", b"own")],
            &[("x", b"11")]
        ));
        assert!(!extracted(&[("._", b"own"), ("x", b"11")], &[("x", b"11")]));
        // and alone it proves nothing
        assert!(!extracted(
            &[("._d", b"attr"), ("d/", b"")],
            &[("d/z", b"1")]
        ));
    }

    #[test]
    fn archive_formats_that_can_be_listed() {
        let t = tempfile::tempdir().unwrap();
        let inside: Files = &[("f", b"data")];
        // different contents: the same bytes would make them duplicates
        for (n, d) in [
            ("a.ZIP", "a"),
            ("b.tar", "b"),
            ("c.tar.gz", "c"),
            ("d.tgz", "d"),
        ] {
            let own: Files = &[("f", b"data"), (d, b"own")];
            pack(t.path(), n, own, SETTLED);
            unpacked(t.path(), d, own);
        }
        for n in ["e.tar.bz2", "f.tar.xz", "g.7z", "h.rar", "broken.zip"] {
            file(t.path(), n, n.as_bytes(), SETTLED);
        }
        for d in ["e", "f", "g", "h", "broken"] {
            unpacked(t.path(), d, inside);
        }
        let r = run(t.path());
        assert_eq!(
            names(&r, Kind::Extracted),
            ["a.ZIP", "b.tar", "c.tar.gz", "d.tgz"]
        );
        assert_eq!(all_names(&r).len(), 4);
    }

    #[test]
    fn a_7z_and_an_egg_beside_their_folder_are_offered_but_no_volume() {
        let t = tempfile::tempdir().unwrap();
        let egg = include_bytes!("../tests/fixtures/archives/plain.egg");
        let cancel = AtomicBool::new(false);
        let numbers: String = (1..=200).map(|n| format!("{n}\n")).collect();
        let held: Files = &[
            ("empty.txt", b""),
            ("numbers.txt", numbers.as_bytes()),
            ("폴더 a/b.txt", b"inside the folder\n"),
            ("한글 파일.txt", b"hello egg and 7z\n"),
        ];
        // the folders first: a 7z of one of them, the EGG of macegg, and a
        // file named like a volume of a set
        unpacked(t.path(), "seven", &[("f", b"data")]);
        unpacked(t.path(), "egg", held);
        unpacked(t.path(), "set.vol1", held);
        let source = tempfile::tempdir().unwrap();
        let inner = source.path().join("f");
        fs::write(&inner, "data").unwrap();
        let sevenz = t.path().join("seven.7z");
        archive_io::create_archive(
            &sevenz,
            &[inner],
            archive::Kind::SevenZ,
            false,
            &cancel,
            |_, _| {},
        )
        .unwrap();
        set_time(&sevenz, ago(SETTLED));
        file(t.path(), "egg.egg", egg, SETTLED);
        let mut other = egg.to_vec();
        other[6] ^= 1;
        file(t.path(), "set.vol1.egg", &other, SETTLED);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Extracted), ["egg.egg", "seven.7z"]);
    }

    #[cfg(unix)]
    #[test]
    fn extracted_does_not_look_through_links() {
        let t = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        pack(t.path(), "a.zip", &[("d/x", b"11")], SETTLED);
        unpacked(out.path(), "d", &[("x", b"11")]);
        fs::create_dir(t.path().join("a")).unwrap();
        std::os::unix::fs::symlink(out.path().join("d"), t.path().join("a/d")).unwrap();
        assert!(all_names(&run(t.path())).is_empty());
    }

    #[test]
    fn extracted_has_bounds() {
        let t = tempfile::tempdir().unwrap();
        let many: Vec<String> = (0..=MAX_LISTED).map(|i| format!("f{i}")).collect();
        let many: Vec<(&str, &[u8])> = many.iter().map(|n| (n.as_str(), &b""[..])).collect();
        let zip = pack(t.path(), "a.zip", &many, SETTLED);
        assert!(list_archive(&zip, archive::Kind::Zip, &|| false).is_err());
        let small: Files = &[("f", b"data")];
        for n in ["b.zip", "c.tar", "d.tgz"] {
            let p = pack(t.path(), n, small, SETTLED);
            let kind = archive::kind_of(n).unwrap();
            assert!(list_archive(&p, kind, &|| false).is_ok());
            // out of time, or cancelled
            assert!(list_archive(&p, kind, &|| true).is_err(), "{n}");
            let asked = std::cell::Cell::new(0);
            let later = || asked.replace(asked.get() + 1) > 0;
            assert!(list_archive(&p, kind, &later).is_err(), "{n}");
        }
    }

    #[test]
    fn cloud_only_archive_is_never_opened() {
        let t = tempfile::tempdir().unwrap();
        pack(t.path(), "a.zip", &[("x", b"11")], 100 * DAY);
        unpacked(t.path(), "a", &[("x", b"11")]);
        let (r, opened) = run_cloud(t.path(), &["a.zip"], 0);
        assert!(opened.is_empty());
        assert!(names(&r, Kind::Extracted).is_empty());
        assert_eq!(marked(&r), [("a.zip".into(), true)]);
    }

    #[test]
    fn recheck_compares_the_archive_with_its_folder_again() {
        let t = tempfile::tempdir().unwrap();
        pack(t.path(), "a.zip", &[("x", b"11")], SETTLED);
        let d = unpacked(t.path(), "a", &[("x", b"11")]);
        let c = only(&run(t.path()));
        assert_eq!(check(&c), Ok(()));
        fs::write(d.join("x"), b"1").unwrap();
        assert_eq!(check(&c), Err(Stale::FolderGone));
        fs::remove_file(d.join("x")).unwrap();
        assert_eq!(check(&c), Err(Stale::FolderGone));
    }

    /// Other bytes, the same file, size and time.
    fn rewrite(path: &Path, data: &[u8]) {
        let t = fs::metadata(path).unwrap().modified().unwrap();
        fs::write(path, data).unwrap();
        set_time(path, t);
    }

    #[test]
    fn recheck_reads_a_duplicate_and_its_kept_file_again() {
        for size in [3usize, 200_000] {
            let t = tempfile::tempdir().unwrap();
            let data = vec![7u8; size];
            let mut other = data.clone();
            other[size - 1] = 8;
            let k = file(t.path(), "k.txt", &data, SETTLED);
            let d = file(t.path(), "k 2.txt", &data, SETTLED);
            let c = only(&run(t.path()));
            assert_eq!(check(&c), Ok(()));
            rewrite(&d, &other);
            assert_eq!(check(&c), Err(Stale::Changed));
            rewrite(&d, &data);
            rewrite(&k, &other);
            assert_eq!(check(&c), Err(Stale::KeptChanged));
        }
    }

    #[test]
    fn recheck_can_be_cancelled_and_does_not_read_the_cloud() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "k.txt", b"dup", SETTLED);
        file(t.path(), "k 2.txt", b"dup", SETTLED);
        let c = only(&run(t.path()));
        let cancel = AtomicBool::new(true);
        assert_eq!(recheck(&c, &cancel), Err(Stale::Cancelled));
        for gone in ["k.txt", "k 2.txt"] {
            let access = Access {
                cloud: &|p, _| p.ends_with(gone),
                open: &|p| {
                    assert!(!p.ends_with(gone), "read from the cloud");
                    crate::platform::open_source(p)
                },
                ..Access::real()
            };
            let got = recheck_with(&c, &AtomicBool::new(false), &access);
            assert_eq!(got, Err(Stale::CloudOnly), "{gone}");
        }
    }

    #[test]
    fn walking_a_download_folder_is_bounded_and_enters_no_link() {
        let t = tempfile::tempdir().unwrap();
        let root = folder(t.path(), "s.download", 100 * DAY);
        let deep = root.join("a/b");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("f"), b"x").unwrap();
        set_time(&deep.join("f"), ago(0));
        for p in [&deep, &root.join("a"), &root] {
            set_time(p, ago(100 * DAY));
        }
        let cancel = AtomicBool::new(false);
        let walk = |depth, entries, link: &dyn Fn(&fs::Metadata) -> bool| {
            newest_within_bounds(&root, &cancel, depth, entries, link, &|_, _| false)
        };
        assert_eq!(walk(2, 3, &|_| false), Some(ago(0)));
        // too deep, too many: cannot tell, so it counts as new
        assert_eq!(walk(1, 3, &|_| false), None);
        assert_eq!(walk(2, 2, &|_| false), None);
        // a junction is counted and not entered
        assert_eq!(walk(2, 3, &|md| md.is_dir()), Some(ago(100 * DAY)));
    }

    #[test]
    fn every_reparse_point_is_a_link() {
        assert!(reparse_attributes(0x400));
        assert!(reparse_attributes(0x410));
        assert!(!reparse_attributes(0x10 | 0x20));
    }

    #[test]
    fn reason_texts() {
        let texts = [
            Reason::Unfinished.text(),
            Reason::Duplicate {
                kept: "/x/a\nb.pdf".into(),
            }
            .text(),
            Reason::Extracted {
                folder: "/x/폴더".into(),
            }
            .text(),
            Reason::Installer.text(),
            Reason::Old { days: 123 }.text(),
        ];
        assert!(texts[1].contains("a?b.pdf"), "{}", texts[1]);
        assert!(texts[2].contains("폴더"));
        // only names and sizes were compared
        assert!(texts[2].contains("내용") || texts[2].contains("content"));
        assert!(texts[2].contains("크기") || texts[2].contains("sizes"));
        assert!(texts[4].contains("123"));
        assert!(texts.iter().all(|t| !t.is_empty() && !t.contains('\n')));
    }
    #[test]
    fn recheck_of_an_unfinished_copy_needs_the_copy_that_stays() {
        let t = tempfile::tempdir().unwrap();
        let whole = file(t.path(), "영상 'a'.zip", b"same content", SETTLED);
        file(t.path(), "영상 'a'.zip.part", b"same content", SETTLED);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Unfinished), ["영상 'a'.zip.part"]);
        let c = only(&r);
        assert_eq!(check(&c), Ok(()));
        // the same size and time, other bytes
        rewrite(&whole, b"other content");
        assert_eq!(check(&c), Err(Stale::KeptChanged));
        rewrite(&whole, b"same content");
        assert_eq!(check(&c), Ok(()));
        fs::remove_file(&whole).unwrap();
        assert_eq!(check(&c), Err(Stale::KeptGone));
    }

    #[test]
    fn recheck_of_identical_unfinished_files_needs_the_newest() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.part", b"same content", 9 * DAY);
        let newest = file(t.path(), "b.part", b"same content", SETTLED);
        let r = run(t.path());
        let c = r.groups[0]
            .items
            .iter()
            .find(|c| c.path.ends_with("a.part"))
            .cloned()
            .unwrap();
        assert_eq!(check(&c), Ok(()));
        fs::remove_file(&newest).unwrap();
        assert_eq!(check(&c), Err(Stale::KeptGone));
    }

    #[test]
    fn an_archive_parser_is_run_with_its_panic_expected() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "bad.zip", b"zip", 200 * DAY);
        folder(t.path(), "bad", HOUR);
        let mut access = Access::real();
        let seen = std::cell::Cell::new(false);
        let index = |_: &Path, _: archive::Kind, _: &dyn Fn() -> bool| -> Result<Index, String> {
            seen.set(crate::term::panic_is_expected());
            panic!("parser");
        };
        access.index = &index;
        let r = scan_access(t.path(), &access, &mut |_| {});
        assert!(seen.get());
        assert_eq!(r.skipped, 1);
        assert!(!crate::term::panic_is_expected(), "reset after the panic");
    }
    /// Three copies of one file, their candidates, and how often each path is
    /// opened while `body` rechecks with one [`Rechecker`].
    fn opens_of_kept(
        known_id: bool,
        body: impl Fn(&Path, &mut dyn FnMut(usize) -> Result<(), Stale>),
    ) -> usize {
        let t = tempfile::tempdir().unwrap();
        let kept = file(t.path(), "k.bin", &vec![7; 200_000], SETTLED);
        for n in 2..5 {
            file(t.path(), &format!("k {n}.bin"), &vec![7; 200_000], SETTLED);
        }
        let items = run(t.path()).groups[0].items.clone();
        assert_eq!(items.len(), 3);
        let opened = std::cell::Cell::new(0);
        let open = |p: &Path| {
            if p == kept {
                opened.set(opened.get() + 1);
            }
            crate::platform::open_source(p)
        };
        let id = |p: &Path| file_id(p, false).ok().filter(|_| known_id);
        let access = Access {
            open: &open,
            id: &id,
            ..Access::real()
        };
        let mut checker = Rechecker::default();
        let cancel = AtomicBool::new(false);
        body(&kept, &mut |i| {
            checker.recheck_with(&items[i], &cancel, &access)
        });
        opened.get()
    }

    #[test]
    fn a_kept_file_is_hashed_once_for_all_its_copies_of_a_run() {
        let reads = opens_of_kept(true, |_, check| {
            for i in 0..3 {
                assert_eq!(check(i), Ok(()));
            }
        });
        assert_eq!(reads, if cfg!(unix) { 1 } else { 3 });
    }

    #[test]
    fn a_kept_file_is_hashed_again_once_its_time_or_file_changed() {
        let reads = opens_of_kept(true, |kept, check| {
            assert_eq!(check(0), Ok(()));
            // written since, so the scan's stamp no longer fits either
            set_time(kept, ago(3 * DAY));
            assert_eq!(check(1), Err(Stale::KeptChanged));
            fs::remove_file(kept).unwrap();
            assert_eq!(check(2), Err(Stale::KeptGone));
        });
        assert_eq!(reads, 1);
    }

    #[test]
    fn a_kept_file_rewritten_with_its_size_and_time_restored_is_noticed() {
        let reads = opens_of_kept(true, |kept, check| {
            assert_eq!(check(0), Ok(()));
            let before = fs::metadata(kept).unwrap().modified().unwrap();
            fs::write(kept, vec![8; 200_000]).unwrap();
            set_time(kept, before);
            assert_eq!(check(1), Err(Stale::KeptChanged));
            assert_eq!(check(2), Err(Stale::KeptChanged));
        });
        assert_eq!(reads, 3);
    }

    #[test]
    fn without_a_file_id_the_kept_file_is_hashed_every_time() {
        let reads = opens_of_kept(false, |_, check| {
            for i in 0..3 {
                assert_eq!(check(i), Ok(()));
            }
        });
        assert_eq!(reads, 3);
    }

    #[test]
    fn only_the_archive_parser_runs_with_its_panic_expected() {
        let t = tempfile::tempdir().unwrap();
        pack(t.path(), "a.zip", &[("f", b"1")], SETTLED);
        unpacked(t.path(), "a", &[("f", b"1")]);
        let expected = std::cell::Cell::new(None);
        let compare = |_: &Index, _: &Path, _: &dyn Fn() -> bool| -> bool {
            expected.set(Some(crate::term::panic_is_expected()));
            panic!("our own comparison");
        };
        let access = Access {
            compare: &compare,
            ..Access::real()
        };
        let r = scan_access(t.path(), &access, &mut |_| {});
        assert_eq!(expected.get(), Some(false), "recorded as any panic");
        assert_eq!(r.skipped, 1, "the scan goes on");
    }

    #[test]
    fn a_marked_folder_or_file_is_listed_without_being_opened() {
        for dir in [false, true] {
            let t = tempfile::tempdir().unwrap();
            let away = t.path().join("한 글 it's.part");
            if dir {
                fs::create_dir(&away).unwrap();
            } else {
                fs::write(&away, "x").unwrap();
                fs::write(t.path().join("same size"), "y").unwrap();
            }
            let access = Access {
                id_opens: true,
                listed: &|p| {
                    let md = fs::symlink_metadata(p).ok()?;
                    p.ends_with("한 글 it's.part").then(|| ListedEntry {
                        dir: md.is_dir(),
                        size: md.len(),
                        modified: md.modified().ok(),
                        ..Default::default()
                    })
                },
                cloud: &|p, _| p.ends_with("한 글 it's.part"),
                id: &|p| {
                    assert!(!p.ends_with("한 글 it's.part"), "opened {p:?}");
                    file_id(p, false).ok()
                },
                ..Access::real()
            };
            let later = SystemTime::now() + Duration::from_secs(200 * DAY);
            let cancel = AtomicBool::new(false);
            let options = Options::default();
            let r = scan_with(t.path(), later, &options, &cancel, &mut |_| {}, &access)
                .unwrap()
                .unwrap();
            assert_eq!(r.skipped, 0, "{dir}");
            let found = r
                .groups
                .iter()
                .flat_map(|g| &g.items)
                .find(|c| c.path.ends_with("한 글 it's.part"));
            // a folder's time is not looked for, so it counts as new: it is
            // never offered
            assert_eq!(found.is_some(), !dir);
            if let Some(c) = found {
                assert!(c.cloud_only);
                // and it can still be deleted
                assert_eq!(recheck_with(c, &cancel, &access), Ok(()));
            }
        }
    }

    #[test]
    fn an_archive_is_not_compared_with_a_folder_that_is_marked() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("a")).unwrap();
        fs::write(t.path().join("a/f"), "x").unwrap();
        fs::write(t.path().join("a.zip"), "not read").unwrap();
        let access = Access {
            cloud: &|p, _| p.ends_with("a"),
            index: &|p, _, _| panic!("listed {p:?}"),
            compare: &|_, f, _| panic!("compared {f:?}"),
            ..Access::real()
        };
        let mut budget = Budget::of(&access);
        let path = t.path().join("a.zip");
        let cancel = AtomicBool::new(false);
        assert_eq!(unpacked_beside(&path, &cancel, &access, &mut budget), None);
        assert_eq!(budget.skipped, 0);
    }

    #[test]
    fn the_newest_time_is_not_looked_for_inside_a_marked_folder() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("far")).unwrap();
        let cancel = AtomicBool::new(false);
        let look = |away: &dyn Fn(&Path, &fs::Metadata) -> bool| {
            newest_within_bounds(t.path(), &cancel, MAX_DEPTH, MAX_WALK, &is_link, away)
        };
        assert!(look(&|_, _| false).is_some());
        assert_eq!(look(&|p, _| p.ends_with("far")), None);
    }

    fn listed_file(size: u64) -> ListedEntry {
        ListedEntry {
            size,
            ..Default::default()
        }
    }

    #[test]
    fn a_file_the_listing_says_is_away_is_not_opened_to_hash() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let access = Access {
            listed: &|_| Some(listed_file(1)),
            open: &|p| panic!("opened {p:?}"),
            ..Access::real()
        };
        let seen = stamp_of(&t.path().join("f"), false).unwrap();
        let cancel = AtomicBool::new(false);
        let got = digest(&t.path().join("f"), &seen, 1, &cancel, &mut |_| {}, &access);
        assert!(matches!(got, Ok(Digest::Cloud)));
    }

    #[test]
    fn a_marked_file_in_the_folder_is_sized_by_its_listing() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("f"), "x").unwrap();
        let zip = pack(t.path(), "a.zip", &[("f", b"1234567")], SETTLED);
        let index = list_archive(&zip, archive::Kind::Zip, &|| false).unwrap();
        let holds = |listed: Listed| {
            tree_in(
                &index,
                Vec::new(),
                t.path(),
                &|| false,
                &|_, _| false,
                listed,
            )
        };
        assert!(!holds(&|_| None), "control: one byte on disk");
        assert!(holds(&|_| Some(listed_file(7))));
    }

    /// A Mac's file system finds a name in another case or normal form.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_folder_beside_an_archive_is_found_as_the_file_system_finds_it() {
        let t = tempfile::tempdir().unwrap();
        for (folder, archive) in [
            ("photos", "Photos.zip"),
            ("\u{1112}\u{1161}\u{11ab}", "한.zip"),
        ] {
            fs::create_dir(t.path().join(folder)).unwrap();
            let found = folder_beside(&t.path().join(archive), &Access::real());
            assert!(found.is_some(), "{archive}");
        }
    }

    /// An old installer the scan took for cloud-only.
    fn cloud_installer(t: &Path, access: &Access) -> Candidate {
        let later = SystemTime::now() + Duration::from_secs(200 * DAY);
        let cancel = AtomicBool::new(false);
        let options = Options::default();
        let r = scan_with(t, later, &options, &cancel, &mut |_| {}, access)
            .unwrap()
            .unwrap();
        r.groups
            .iter()
            .flat_map(|g| &g.items)
            .next()
            .unwrap()
            .clone()
    }

    #[cfg(unix)]
    #[test]
    fn a_cloud_file_swapped_for_one_of_the_same_size_and_time_is_not_deleted() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("한 글 it's.dmg");
        fs::write(&p, "one").unwrap();
        let time = fs::metadata(&p).unwrap().modified().unwrap();
        let access = Access {
            cloud: &|_, _| true,
            id_opens: false,
            ..Access::real()
        };
        let c = cloud_installer(t.path(), &access);
        let cancel = AtomicBool::new(false);
        assert_eq!(recheck_with(&c, &cancel, &access), Ok(()), "control");
        // made beside it and moved over it, as `cp -p` then `mv` would
        let other = t.path().join("other");
        fs::write(&other, "two").unwrap();
        set_time(&other, time);
        fs::rename(&other, &p).unwrap();
        assert_eq!(recheck_with(&c, &cancel, &access), Err(Stale::Changed));
        // downloaded since, and still the other file
        assert_eq!(
            recheck_with(&c, &cancel, &Access::real()),
            Err(Stale::Changed)
        );
    }

    #[test]
    fn where_an_id_opens_the_file_one_downloaded_since_is_listed_anew() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a.dmg"), "one").unwrap();
        let scan = Access {
            cloud: &|_, _| true,
            id_opens: true,
            ..Access::real()
        };
        let c = cloud_installer(t.path(), &scan);
        let now = Access {
            cloud: &|_, _| false,
            id_opens: true,
            id: &|p| panic!("asked the id of {p:?}"),
            ..Access::real()
        };
        let cancel = AtomicBool::new(false);
        assert_eq!(recheck_with(&c, &cancel, &now), Err(Stale::Changed));
        // the listing tells nothing of it: not looked at, not deleted
        fs::remove_file(t.path().join("a.dmg")).unwrap();
        assert_eq!(recheck_with(&c, &cancel, &now), Err(Stale::Changed));
    }
}
