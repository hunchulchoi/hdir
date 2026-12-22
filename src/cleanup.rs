//! What could be cleaned up in a folder (the Downloads folder), in groups.
//! The engine only reports: it never deletes, moves or changes anything.
//! It looks at the folder's direct children and never follows a symlink.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime};

use unicode_normalization::UnicodeNormalization;

use crate::checksum::Sha256;
use crate::i18n::t;
use crate::permdel::{FileId, file_id};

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
    /// An archive with a folder of its name beside it.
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
        let name = |p: &Path| -> String {
            let name = p.file_name().unwrap_or(p.as_os_str()).to_string_lossy();
            name.chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .collect()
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
                t("압축을 푼 폴더가 있음:", "Has a folder:"),
                name(folder),
                t("전부 풀렸는지는 확인 안 됨", "extraction not verified"),
            ),
            Reason::Installer => t("설치 파일", "Installer").into(),
            Reason::Old { days } => format!(
                "{days}{}",
                t("일 동안 수정 안 함", " days without a change")
            ),
        }
    }
}

#[derive(Debug, Clone)]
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
    /// The same for the kept file of a duplicate.
    kept: Option<Stamp>,
}

/// Which file a path was, and in what state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    id: Option<FileId>,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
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
    /// changed while being read.
    pub skipped: usize,
    /// Files left out of the duplicates because reading them would download
    /// them.
    pub cloud_only: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Listed { entries: usize },
    Hashing { path: PathBuf, read: u64, size: u64 },
}

const PARTIAL: &[&str] = &[
    ".crdownload",
    ".part",
    ".partial",
    ".download",
    ".opdownload",
    ".aria2",
];
/// A data file beside `<name><suffix>` belongs to that download.
const COMPANIONS: &[&str] = &[".aria2", ".part"];
const ARCHIVES: &[&str] = &[
    ".tar.gz", ".tar.bz2", ".tar.xz", ".tgz", ".tar", ".zip", ".7z", ".rar",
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

/// macOS `SF_DATALESS` (sys/stat.h, not in the libc crate): the content is
/// held by a file provider (iCloud Drive and others) and reading fetches it.
#[cfg(any(target_os = "macos", test))]
fn dataless_flags(flags: u32) -> bool {
    flags & 0x4000_0000 != 0
}

/// Windows `FILE_ATTRIBUTE_OFFLINE`, `RECALL_ON_OPEN` and
/// `RECALL_ON_DATA_ACCESS`: reading fetches the content.
#[cfg(any(windows, test))]
fn recall_attributes(attributes: u32) -> bool {
    attributes & (0x1000 | 0x4_0000 | 0x40_0000) != 0
}

/// Windows `FILE_ATTRIBUTE_HIDDEN` and `SYSTEM` (desktop.ini).
#[cfg(any(windows, test))]
fn hidden_attributes(attributes: u32) -> bool {
    attributes & (0x2 | 0x4) != 0
}

/// Whether the content is not on this machine, so that reading the file
/// would download it. Told by the metadata alone; Linux has no such mark.
fn is_cloud_only(md: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        dataless_flags(md.st_flags())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        recall_attributes(md.file_attributes())
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = md;
        false
    }
}

/// How the scan asks about and opens a file, so a test can answer itself.
struct Access<'a> {
    /// [`is_cloud_only`] of the metadata of a path.
    cloud: &'a dyn Fn(&Path, &fs::Metadata) -> bool,
    open: &'a dyn Fn(&Path) -> io::Result<Option<fs::File>>,
}

impl Access<'static> {
    fn real() -> Self {
        Access {
            cloud: &|_, md| is_cloud_only(md),
            open: &crate::platform::open_source,
        }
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

/// The newest modification time of a folder and all that is in it, links not
/// followed. `None`: not all of it could be read, or cancelled.
fn newest_within(dir: &Path, cancel: &AtomicBool) -> Option<SystemTime> {
    let mut newest = fs::symlink_metadata(dir).ok()?.modified().ok()?;
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).ok()? {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let e = e.ok()?;
            let md = e.metadata().ok()?;
            newest = newest.max(md.modified().ok()?);
            if md.is_dir() {
                todo.push(e.path());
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
        let cloud = listed.is_file() && (access.cloud)(&e.path(), &listed);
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
        let modified = if is_dir && suffix_of(name.as_encoded_bytes(), PARTIAL).is_some() {
            newest_within(&e.path(), cancel)
        } else {
            md.modified().ok()
        };
        out.push(Entry {
            id: file_id(&e.path(), false).ok(),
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
    Ok(out)
}

/// The folder of the archive's stem beside it, if it holds anything.
fn extracted_folder(e: &Entry) -> Option<PathBuf> {
    let name = e.name.as_encoded_bytes();
    let suffix = suffix_of(name, ARCHIVES)?;
    let stem = crate::platform::os_bytes(&e.name);
    let stem = stem[..stem.len() - suffix.len()].to_vec();
    let folder = e.path.with_file_name(crate::platform::os_from_bytes(stem));
    filled_folder(&folder).then_some(folder)
}

/// A real folder (not a link to one) with something in it.
fn filled_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|md| md.is_dir())
        && fs::read_dir(path).is_ok_and(|mut d| d.next().is_some_and(|e| e.is_ok()))
}

fn classify(e: &Entry, now: SystemTime, options: &Options) -> Option<Reason> {
    let name = e.name.as_encoded_bytes();
    let age = age(now, e.modified);
    if suffix_of(name, PARTIAL).is_some() {
        return (age >= RUNNING).then_some(Reason::Unfinished);
    }
    if e.is_dir {
        return None;
    }
    if let Some(folder) = extracted_folder(e) {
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
fn as_listed(f: &fs::File, e: &Entry) -> io::Result<bool> {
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
    e: &Entry,
    limit: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    access: &Access,
) -> io::Result<Digest> {
    let changed = || io::Error::other("changed while being read");
    // asked again right before the open
    if (access.cloud)(&e.path, &fs::symlink_metadata(&e.path)?) {
        return Ok(Digest::Cloud);
    }
    let mut f = (access.open)(&e.path)?.ok_or_else(changed)?;
    let (dev, ino) = crate::platform::handle_key(&f)?;
    if e.id != Some(FileId(dev, ino)) || !as_listed(&f, e)? {
        return Err(changed());
    }
    let size = e.len.min(limit);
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
            path: e.path.clone(),
            read,
            size,
        });
    }
    if !as_listed(&f, e)? {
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
) -> Option<Vec<Vec<&'a Entry>>> {
    let mut sets: BTreeMap<Hash, Vec<&Entry>> = BTreeMap::new();
    for &e in files {
        match digest(e, limit, cancel, progress, access) {
            Ok(Digest::Done(h)) => sets.entry(h).or_default().push(e),
            Ok(Digest::Cloud) => {
                left.cloud.insert(e.path.clone());
            }
            Ok(Digest::Cancelled) => return None,
            Err(_) => left.skipped += 1,
        }
    }
    Some(sets.into_values().filter(|s| s.len() > 1).collect())
}

#[derive(Default)]
struct Duplicates {
    /// The extra copies, with the file kept for each.
    extra: HashMap<PathBuf, (PathBuf, Stamp)>,
    /// Every name of a kept file.
    kept: HashSet<PathBuf>,
    left: LeftOut,
}

/// The exact duplicates among `files` (regular, not empty). `None`:
/// cancelled.
fn duplicates(
    files: &[&Entry],
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    access: &Access,
) -> Option<Duplicates> {
    let mut out = Duplicates::default();
    let mut sizes: BTreeMap<u64, Vec<&Entry>> = BTreeMap::new();
    for &e in files {
        sizes.entry(e.len).or_default().push(e);
    }
    for (size, same_size) in sizes {
        if same_size.len() < 2 {
            continue;
        }
        // one name of each file: hard links are one file
        let mut names: HashMap<(u64, u64), Vec<&Entry>> = HashMap::new();
        let mut ones: Vec<&Entry> = Vec::new();
        for e in same_size {
            let Some(FileId(dev, ino)) = e.id else {
                out.left.skipped += 1;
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
            for set in sets {
                whole.extend(by_hash(&set, size, cancel, progress, left, access)?);
            }
            sets = whole;
        }
        for set in sets {
            let all: Vec<&Entry> = set
                .iter()
                .filter_map(|e| e.id)
                .flat_map(|FileId(dev, ino)| names[&(dev, ino)].iter().copied())
                .collect();
            let Some(&keep) = all.iter().min_by_key(|e| {
                (
                    copy_marked(&e.name),
                    e.modified.is_none(),
                    e.modified,
                    &e.name,
                )
            }) else {
                continue;
            };
            // deleting one of several names frees nothing
            let extra: Vec<&&Entry> = all
                .iter()
                .filter(|e| {
                    e.id != keep.id
                        && !e.linked
                        && e.id.is_some_and(|FileId(d, i)| names[&(d, i)].len() == 1)
                })
                .collect();
            for e in extra {
                out.extra
                    .insert(e.path.clone(), (keep.path.clone(), keep.stamp()));
            }
            out.kept.extend(
                all.iter()
                    .filter(|e| e.id == keep.id)
                    .map(|e| e.path.clone()),
            );
        }
    }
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
            total_size: items.iter().filter_map(|c| c.size).sum(),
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
    /// The folder that suggested an archive was extracted is gone or empty.
    FolderGone,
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
    })
}

fn unchanged(path: &Path, seen: &Stamp, gone: Stale, changed: Stale) -> Result<(), Stale> {
    match stamp_of(path, seen.is_dir) {
        Ok(now) if now == *seen => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(gone),
        _ => Err(changed),
    }
}

/// Ask again, just before deleting `c`, whether it is still what was listed:
/// the same file of the same size and time, and for a duplicate the kept file
/// too. A rewrite that keeps size and time is not seen. A folder is walked,
/// so call it off the UI thread.
pub fn recheck(c: &Candidate) -> Result<(), Stale> {
    unchanged(&c.path, &c.seen, Stale::Gone, Stale::Changed)?;
    match &c.reason {
        Reason::Duplicate { kept } => {
            let Some(seen) = &c.kept else {
                return Err(Stale::KeptChanged);
            };
            unchanged(kept, seen, Stale::KeptGone, Stale::KeptChanged)
        }
        Reason::Extracted { folder } if !filled_folder(folder) => Err(Stale::FolderGone),
        _ => Ok(()),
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
    let files: Vec<&Entry> = offered
        .iter()
        .copied()
        .filter(|e| !e.is_dir && e.len > 0)
        .filter(|e| suffix_of(e.name.as_encoded_bytes(), PARTIAL).is_none())
        .collect();
    // neither offered as a copy nor kept: comparing would download them
    let (away, files): (Vec<&Entry>, Vec<&Entry>) = files.into_iter().partition(|e| e.cloud);
    let Some(dups) = duplicates(&files, cancel, progress, access) else {
        return Ok(None);
    };
    let found = offered
        .into_iter()
        .filter(|e| !dups.kept.contains(&e.path))
        .filter_map(|e| {
            let (reason, kept) = match dups.extra.get(&e.path) {
                Some((path, seen)) => (Reason::Duplicate { kept: path.clone() }, Some(*seen)),
                None => (classify(e, now, options)?, None),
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
        skipped: dups.left.skipped,
        cloud_only: away.len() + dups.left.cloud.len(),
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
    pub rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
}

impl Scan {
    pub fn spawn(root: PathBuf, now: SystemTime, options: Options) -> Self {
        let (tx, rx) = mpsc::channel();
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
                let end = match scan(&root, now, &options, &flag, &mut progress) {
                    Ok(Some(report)) => Msg::Done(report),
                    Ok(None) => Msg::Cancelled,
                    Err(e) => Msg::Failed(e.to_string()),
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
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 60 * 60;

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
            file(t.path(), &format!("a{i}.{ext}"), b"x", 25 * HOUR);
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
            file(t.path(), &format!("i{i}.{ext}"), &vec![1; i + 1], HOUR);
        }
        file(t.path(), "old 한글 'q\" name.txt", b"hello", 90 * DAY);
        file(t.path(), "young.txt", b"hello!!", 90 * DAY - 1);
        file(t.path(), "future.txt", b"f", 0);
        set_time(
            &t.path().join("future.txt"),
            now() + Duration::from_secs(DAY),
        );
        folder(t.path(), "old folder", 400 * DAY);
        folder(t.path(), "folder.dmg", 400 * DAY);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Installer).len(), 8);
        assert_eq!(names(&r, Kind::Old), ["old 한글 'q\" name.txt"]);
        let kinds: Vec<Kind> = r.groups.iter().map(|g| g.kind).collect();
        assert_eq!(kinds, [Kind::Installer, Kind::Old]);
        assert_eq!(r.groups[0].total_size, 36);
        assert_eq!(r.groups[1].items[0].size, Some(5));
        assert_eq!(r.groups[1].items[0].modified, Some(ago(90 * DAY)));
        assert_eq!(r.groups[1].items[0].reason, Reason::Old { days: 90 });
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
            assert_eq!(keeper(&[(plain, HOUR), (copy, 9 * HOUR)]), plain, "{copy}");
        }
    }

    #[test]
    fn then_the_oldest_then_the_name() {
        assert_eq!(keeper(&[("a.pdf", HOUR), ("z.pdf", 9 * HOUR)]), "z.pdf");
        assert_eq!(keeper(&[("c.pdf", HOUR), ("b.pdf", HOUR)]), "b.pdf");
        // a year is not a copy number
        assert_eq!(
            keeper(&[("r 2024.pdf", 9 * HOUR), ("z.pdf", HOUR)]),
            "r 2024.pdf"
        );
    }

    #[test]
    fn duplicates_need_the_same_content_and_a_size() {
        let t = tempfile::tempdir().unwrap();
        let mut a = vec![7u8; 200_000];
        file(t.path(), "a.bin", &a, HOUR);
        // same size, same first 64 KiB, different at the end
        *a.last_mut().unwrap() = 8;
        file(t.path(), "b.bin", &a, HOUR);
        file(t.path(), "c.bin", &a, 2 * HOUR);
        file(t.path(), "d.bin", b"abc", HOUR);
        file(t.path(), "e.bin", b"abd", HOUR);
        file(t.path(), "z1", b"", HOUR);
        file(t.path(), "z2", b"", HOUR);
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
    fn unfinished_files_are_not_part_of_duplicates() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.part", b"same", 100 * DAY);
        file(t.path(), "a.txt", b"same", HOUR);
        file(t.path(), "b.part", b"same", HOUR);
        let r = run(t.path());
        assert_eq!(all_names(&r), ["a.part"]);
        assert_eq!(names(&r, Kind::Unfinished), ["a.part"]);
    }

    #[cfg(unix)]
    #[test]
    fn hard_links_are_not_duplicates() {
        let t = tempfile::tempdir().unwrap();
        let a = file(t.path(), "a.txt", b"one", 100 * DAY);
        fs::hard_link(&a, t.path().join("b.txt")).unwrap();
        let r = run(t.path());
        assert!(names(&r, Kind::Duplicate).is_empty());
        // no file is kept here: both may be old
        assert_eq!(names(&r, Kind::Old), ["a.txt", "b.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_hard_linked_name_frees_nothing_and_no_name_of_the_kept_file_is_offered() {
        let t = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        // the kept file has a second name in the folder
        let a = file(t.path(), "a.txt", b"one", 100 * DAY);
        fs::hard_link(&a, t.path().join("a (1).txt")).unwrap();
        file(t.path(), "copy.txt", b"one", HOUR);
        // a copy with another name outside the folder
        file(t.path(), "k.txt", b"two!", 100 * DAY);
        let l = file(t.path(), "k (1).txt", b"two!", HOUR);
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
        file(t.path(), "a", b"same", HOUR);
        file(t.path(), "b", b"same", HOUR);
        let c = file(t.path(), "c", b"same", 9 * HOUR);
        fs::set_permissions(&c, fs::Permissions::from_mode(0o0)).unwrap();
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Duplicate), ["b"]);
        assert_eq!(r.skipped, 1);
    }

    #[test]
    fn file_changed_while_read_is_left_out_and_counted() {
        let t = tempfile::tempdir().unwrap();
        let data = vec![1u8; 300_000];
        file(t.path(), "a", &data, HOUR);
        file(t.path(), "b", &data, HOUR);
        let c = file(t.path(), "c", &data, 9 * HOUR);
        let cancel = AtomicBool::new(false);
        let r = scan(t.path(), now(), &Options::default(), &cancel, &mut |p| {
            if matches!(&p, Progress::Hashing { path, .. } if path.ends_with("c")) {
                set_time(&c, ago(2 * HOUR));
            }
        })
        .unwrap()
        .unwrap();
        assert_eq!(names(&r, Kind::Duplicate), ["b"]);
        assert_eq!(r.skipped, 1);
    }

    #[test]
    fn cancel_during_hashing() {
        let t = tempfile::tempdir().unwrap();
        let data = vec![1u8; 300_000];
        file(t.path(), "a", &data, HOUR);
        file(t.path(), "b", &data, HOUR);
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
        file(t.path(), a, b"q", HOUR);
        file(t.path(), b, b"q", HOUR);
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
        set_time(&a, ago(HOUR));
        set_time(&b, ago(9 * HOUR));
        let r = run(t.path());
        assert_eq!(r.groups[0].items[0].path, a);
        assert_eq!(r.groups[0].items[0].reason, Reason::Duplicate { kept: b });
    }

    fn filled(dir: &Path, name: &str) -> PathBuf {
        let p = folder(dir, name, HOUR);
        fs::write(p.join("x"), b"x").unwrap();
        p
    }

    #[test]
    fn archives_with_a_filled_folder_of_the_same_stem() {
        let t = tempfile::tempdir().unwrap();
        let archives = [
            "a.ZIP",
            "b.tar",
            "c.tar.gz",
            "d.tgz",
            "e.tar.bz2",
            "f.tar.xz",
            "g.7z",
            "h.rar",
            "한글 v1.2.zip",
        ];
        for (i, a) in archives.iter().enumerate() {
            file(t.path(), a, &vec![1; i + 1], HOUR);
        }
        for d in ["a", "b", "c", "d", "e", "f", "g", "h", "한글 v1.2"] {
            filled(t.path(), d);
        }
        // no folder, an empty one, a file of that name
        file(t.path(), "n.zip", b"n", HOUR);
        file(t.path(), "o.zip", b"oo", HOUR);
        folder(t.path(), "o", HOUR);
        file(t.path(), "p.zip", b"ppp", HOUR);
        file(t.path(), "p", b"pppp", HOUR);
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Extracted), archives);
        assert_eq!(all_names(&r).len(), archives.len());
        assert_eq!(
            r.groups[0].items[0].reason,
            Reason::Extracted {
                folder: t.path().join("a")
            }
        );
    }

    #[test]
    fn duplicate_before_extracted_before_old() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.zip", b"zip", 100 * DAY);
        file(t.path(), "a (1).zip", b"zip", 100 * DAY);
        filled(t.path(), "a");
        filled(t.path(), "a (1)");
        file(t.path(), "b.zip", b"bbbb", 100 * DAY);
        filled(t.path(), "b");
        let r = run(t.path());
        assert_eq!(names(&r, Kind::Duplicate), ["a (1).zip"]);
        assert_eq!(names(&r, Kind::Extracted), ["b.zip"]);
        assert_eq!(all_names(&r).len(), 2);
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
        // the folder is only a hint
        assert!(texts[2].contains("확인 안 됨") || texts[2].contains("not verified"));
        assert!(texts[4].contains("123"));
        assert!(texts.iter().all(|t| !t.is_empty() && !t.contains('\n')));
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
        file(t.path(), "k.txt", b"dup", HOUR);
        file(t.path(), "k 2.txt", b"dup", HOUR);
        file(t.path(), "a.zip", b"zipped", HOUR);
        filled(t.path(), "a");
        file(t.path(), "i.dmg", b"inst", HOUR);
        file(t.path(), "o.txt", b"ooooooo", 100 * DAY);
        let r = run(t.path());
        assert_eq!(all_names(&r).len(), 6);
        for c in r.groups.iter().flat_map(|g| &g.items) {
            assert_eq!(recheck(c), Ok(()), "{:?}", c.path);
        }
    }

    #[test]
    fn recheck_sees_a_candidate_that_changed_or_left() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "o.txt", b"old", 100 * DAY);
        let c = only(&run(t.path()));
        // same size, written since
        set_time(&p, ago(HOUR));
        assert_eq!(recheck(&c), Err(Stale::Changed));
        // same time, another size
        file(t.path(), "o.txt", b"older", 100 * DAY);
        assert_eq!(recheck(&c), Err(Stale::Changed));
        // same size and time, another file (kept alive so the id is not reused)
        fs::rename(&p, t.path().join("was")).unwrap();
        file(t.path(), "o.txt", b"old", 100 * DAY);
        assert_eq!(recheck(&c), Err(Stale::Changed));
        fs::remove_file(&p).unwrap();
        assert_eq!(recheck(&c), Err(Stale::Gone));
        fs::create_dir(&p).unwrap();
        assert_eq!(recheck(&c), Err(Stale::Changed));
    }

    #[cfg(unix)]
    #[test]
    fn recheck_does_not_follow_a_link_put_in_place() {
        let t = tempfile::tempdir().unwrap();
        let p = file(t.path(), "o.txt", b"old", 100 * DAY);
        let c = only(&run(t.path()));
        fs::rename(&p, t.path().join("was")).unwrap();
        std::os::unix::fs::symlink(t.path().join("was"), &p).unwrap();
        assert_eq!(recheck(&c), Err(Stale::Changed));
    }

    #[test]
    fn recheck_sees_a_download_folder_that_started_again() {
        let t = tempfile::tempdir().unwrap();
        let d = folder(t.path(), "s.download", 100 * DAY);
        let inner = file(&d, "in", b"i", 100 * DAY);
        set_time(&d, ago(100 * DAY));
        let c = only(&run(t.path()));
        set_time(&inner, ago(HOUR));
        assert_eq!(recheck(&c), Err(Stale::Changed));
    }

    #[test]
    fn recheck_needs_the_kept_file_unchanged() {
        let t = tempfile::tempdir().unwrap();
        let k = file(t.path(), "k.txt", b"dup", HOUR);
        file(t.path(), "k 2.txt", b"dup", HOUR);
        let c = only(&run(t.path()));
        set_time(&k, ago(2 * HOUR));
        assert_eq!(recheck(&c), Err(Stale::KeptChanged));
        fs::remove_file(&k).unwrap();
        assert_eq!(recheck(&c), Err(Stale::KeptGone));
        // the candidate itself became the kept name's file
        #[cfg(unix)]
        {
            fs::hard_link(&c.path, &k).unwrap();
            assert_eq!(recheck(&c), Err(Stale::KeptChanged));
        }
    }

    #[test]
    fn recheck_needs_the_extracted_folder() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.zip", b"zipped", HOUR);
        let d = filled(t.path(), "a");
        let c = only(&run(t.path()));
        fs::remove_file(d.join("x")).unwrap();
        assert_eq!(recheck(&c), Err(Stale::FolderGone));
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
            match scan.rx.recv_timeout(Duration::from_secs(10)).unwrap() {
                Msg::Progress(_) => {}
                end => return end,
            }
        }
    }

    #[test]
    fn worker_sends_progress_and_the_report() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.dmg", b"x", HOUR);
        let scan = Scan::spawn(t.path().into(), now(), Options::default());
        let first = scan.rx.recv_timeout(Duration::from_secs(10)).unwrap();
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
    fn cloud_only_is_read_from_the_flags_and_attributes() {
        // SF_DATALESS
        assert!(dataless_flags(0x4000_0000));
        assert!(dataless_flags(0x4000_0020));
        assert!(!dataless_flags(0));
        assert!(!dataless_flags(0x8020));
        // OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
        for a in [0x1000, 0x4_0000, 0x40_0000] {
            assert!(recall_attributes(a | 0x20), "{a:#x}");
        }
        // ARCHIVE, REPARSE_POINT, PINNED
        assert!(!recall_attributes(0x20 | 0x400 | 0x8_0000));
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
        file(t.path(), "b (1).txt", b"same", HOUR);
        file(t.path(), "b (2).txt", b"same", 2 * HOUR);
        file(t.path(), "c (1).txt", b"same", HOUR);
        let (r, opened) = run_cloud(t.path(), &["a.txt", "c (1).txt"], 0);
        assert!(!opened.iter().any(|n| n == "a.txt" || n == "c (1).txt"));
        assert_eq!(opened.len(), 2, "{opened:?}");
        assert_eq!(names(&r, Kind::Duplicate), ["b (1).txt"]);
        assert_eq!(kept_of(&r.groups[0].items[0]), "b (2).txt");
        assert_eq!((r.cloud_only, r.skipped), (2, 0));
        // old by its time: no reading needed, but marked
        assert_eq!(
            marked(&r),
            [("b (1).txt".into(), false), ("a.txt".into(), true)]
        );
    }

    #[test]
    fn cloud_only_is_marked_on_the_other_groups() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "u.part", b"u", 100 * DAY);
        file(t.path(), "a.zip", b"zipped", HOUR);
        filled(t.path(), "a");
        file(t.path(), "i.dmg", b"inst", HOUR);
        file(t.path(), "o.txt", b"old", 100 * DAY);
        let all = ["u.part", "a.zip", "i.dmg", "o.txt"];
        let (r, opened) = run_cloud(t.path(), &all, 0);
        assert!(opened.is_empty());
        assert_eq!(marked(&r), all.map(|n| (n.to_string(), true)));
        // the unfinished one is not looked at for duplicates anyway
        assert_eq!(r.cloud_only, 3);
        for c in r.groups.iter().flat_map(|g| &g.items) {
            assert_eq!(recheck(c), Ok(()));
        }
    }

    #[test]
    fn file_evicted_after_the_listing_is_not_opened() {
        let t = tempfile::tempdir().unwrap();
        file(t.path(), "a.txt", b"same", 100 * DAY);
        file(t.path(), "b.txt", b"same", HOUR);
        file(t.path(), "c.txt", b"same", HOUR);
        let (r, opened) = run_cloud(t.path(), &["a.txt"], 1);
        assert_eq!(opened, ["b.txt", "c.txt"]);
        assert_eq!(names(&r, Kind::Duplicate), ["c.txt"]);
        assert_eq!((r.cloud_only, r.skipped), (1, 0));
        assert!(marked(&r).contains(&("a.txt".into(), true)));
    }
}
