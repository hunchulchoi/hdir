//! The record of what was done (HDIR-568): one JSON line for each file
//! operation in `log/journal.jsonl` of the config folder, written when the
//! operation ends. It never leaves this computer.
//!
//! Names and paths are kept exactly (undo and `o` need them); only the reason
//! of a failure is masked. The text shown is built when the record is read.
//! The file is only appended to and cut back: lines of an operation this
//! version does not know are passed over and kept, also by a clear of the
//! list, until they are too old.
//!
//! An undo (from the window, or Ctrl+Z) adds a line of its own that names the
//! record ([`UndoLine`]); the record's line is never changed. A version from
//! before passes that line over.
//!
//! An item is `ok`, `partial` (some of it was done) or `failed`; an operation
//! with nothing done is not written (the failure log has it).
//!
//! **Identity** (`dev`, `ino`, `size`, `mtime`) is a hint: what was seen
//! after the operation, by the writing thread or in the job's own marks (a
//! move). Another program may have changed the file since. What reverses an
//! operation from a record (part 1b) has to look at the file again and must
//! not act on the record alone. A folder that was merged into one that was
//! there has none.
//!
//! **Known limit:** looking at a file on a mount that hangs blocks the writing
//! thread; the records behind it wait, and are lost if hdir ends first or more
//! than [`QUEUE`] of them wait.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::clock::civil_to_unix;
use crate::record_file::{self, Counted, Message, Rules, Snapshot, wait_for};

/// Days a record is kept (`journal_keep_days`).
pub const KEEP_DAYS: u32 = 30;
/// Records kept.
pub const MAX_ENTRIES: usize = 5000;
/// How far the file may run over before it is cut back.
const SLACK: usize = 100;
/// Lines looked at for the oldest time.
const OLDEST_LINES: usize = 100;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// A file over [`MAX_BYTES`] is cut back to this.
const TRIM_TO: usize = 7 * 1024 * 1024;
const MAX_READ: u64 = 16 * 1024 * 1024;
/// Items named in one record; the rest are counted.
pub const MAX_ITEMS: usize = 1000;
const FILE: &str = "journal.jsonl";
const LOCK: &str = "journal.lock";
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// Operations waiting to be written.
const QUEUE: usize = 1024;
const DAY: i64 = 86_400;

/// A name or a path as it is, also one that is no text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Stored {
    Text(String),
    /// Unix: the bytes of one that is not UTF-8.
    Bytes {
        bytes: Vec<u8>,
    },
    /// Windows: the units of one that is not UTF-16.
    Wide {
        wide: Vec<u16>,
    },
}

impl Default for Stored {
    fn default() -> Self {
        Stored::Text(String::new())
    }
}

impl Stored {
    pub fn of(s: impl AsRef<OsStr>) -> Stored {
        let s = s.as_ref();
        if let Some(text) = s.to_str() {
            return Stored::Text(text.to_string());
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            Stored::Bytes {
                bytes: s.as_bytes().to_vec(),
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            Stored::Wide {
                wide: s.encode_wide().collect(),
            }
        }
    }

    pub fn os(&self) -> OsString {
        match self {
            Stored::Text(t) => t.into(),
            #[cfg(unix)]
            Stored::Bytes { bytes } => {
                use std::os::unix::ffi::OsStringExt;
                OsString::from_vec(bytes.clone())
            }
            #[cfg(windows)]
            Stored::Wide { wide } => {
                use std::os::windows::ffi::OsStringExt;
                OsString::from_wide(wide)
            }
            // (written on the other system: as near as it can be told)
            #[cfg(not(unix))]
            Stored::Bytes { bytes } => String::from_utf8_lossy(bytes).into_owned().into(),
            #[cfg(not(windows))]
            Stored::Wide { wide } => String::from_utf16_lossy(wide).into(),
        }
    }

    /// As one harmless line.
    pub fn shown(&self) -> String {
        crate::compare_view::sanitize(&self.os().to_string_lossy().replace(['\r', '\n'], " "))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// `local` or `remote`.
    pub kind: String,
    /// The server's name, as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub dir: Stored,
}

impl Place {
    pub fn new(host: Option<&str>, dir: &Path) -> Place {
        Place {
            kind: if host.is_some() { "remote" } else { "local" }.to_string(),
            host: host.map(str::to_string),
            dir: Stored::of(dir),
        }
    }
}

pub const OK: &str = "ok";
pub const FAILED: &str = "failed";
/// Some of it was done and some not.
pub const PARTIAL: &str = "partial";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub name: Stored,
    /// The new name, of a rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Stored>,
    /// Where it was, when that is not [`Entry::src`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<Stored>,
    /// Where it went, when that is not [`Entry::dst`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_dir: Option<Stored>,
    /// [`OK`], [`PARTIAL`] or [`FAILED`].
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Which file it is: device and inode, or volume serial and file index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ino: Option<u64>,
    /// Modified, in unix nanoseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    /// The entry of the trash ([`crate::trash::TrashedItem`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash_id: Option<Stored>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trashed_at: Option<i64>,
    /// Of a folder that was copied, where the copy counted them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<u64>,
    /// A folder that went into one that was there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merged: bool,
    /// It replaced a file that was there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overwritten: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// The number of the step, of a recipe; its kind is then the name
    /// ([`crate::recipe_text::step_key`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<usize>,
    /// Nothing can take it back: a command, a service.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_undo: bool,
    /// Permission bits before and after a change of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_was: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_now: Option<u32>,
    /// User and group before and after a change of the owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_was: Option<(u32, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_now: Option<(u32, u32)>,
    /// A folder that was changed with all below it: only its own values are
    /// kept.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub recursive: bool,
    /// Status change time after a change of permissions, in unix nanoseconds
    /// (Unix).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctime: Option<i64>,
}

impl Item {
    pub fn new(name: impl AsRef<OsStr>, failed: Option<&str>) -> Item {
        Item {
            name: Stored::of(name),
            result: if failed.is_some() { FAILED } else { OK }.to_string(),
            reason: failed
                .filter(|r| !r.is_empty())
                .map(crate::failure_log::mask),
            ..Item::default()
        }
    }

    pub fn ok(&self) -> bool {
        self.result == OK
    }

    /// Something of it was done.
    pub fn did(&self) -> bool {
        self.ok() || self.result == PARTIAL
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    #[default]
    Copy,
    Move,
    Trash,
    Delete,
    Rename,
    BatchRename,
    Mkdir,
    NewFile,
    /// A deploy recipe that was run; its items are its steps. The files it
    /// copied have records of their own.
    Recipe,
    /// A change of permissions.
    Chmod,
    /// A change of the owner or group.
    Chown,
    /// Items put back from the trash view.
    Restore,
    /// Items deleted for good from the trash view.
    Purge,
    /// A `quiet` or `screen` action of a plugin that was run. Its first item
    /// is the action, the others are what the plugin said it did.
    Plugin,
}

/// The plugin a record is of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct By {
    /// Its folder's name.
    pub name: String,
    pub title: Stored,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    /// Local time with its offset, `2026-12-31T10:20:30+09:00`.
    pub ts: String,
    #[serde(default)]
    pub version: String,
    pub op: Op,
    /// The name of the recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<Stored>,
    /// Who did it, when that was a plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<By>,
    /// Lines of a plugin's report that could not be read.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub malformed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<Place>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dst: Option<Place>,
    /// The folder `src` of a move within a server, by device and inode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src_id: Option<(u64, u64)>,
    /// Every item that replaced a file says so. Without it (versions before
    /// did not for an SFTP download) that cannot be told of a download.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub knows_replaced: bool,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub items_truncated: usize,
    /// The entry of the undo stack that reverses this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo_id: Option<String>,
    /// What the undo lines of the file say of it; not on its own line.
    #[serde(skip)]
    pub undone: Undone,
}

/// The `op` of the line an undo adds. Older versions pass it over and keep it.
const UNDO: &str = "undo";

/// One item an undo dealt with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoItem {
    /// Where it was before the operation: what names it in the record.
    pub path: Stored,
    /// [`OK`] or [`FAILED`].
    pub result: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Where an item that did not go back is now: an undo left it under
    /// another name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<Stored>,
}

/// The line added when a record is undone; its record's line never changes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoLine {
    pub id: String,
    pub ts: String,
    #[serde(default)]
    pub version: String,
    pub op: String,
    /// The record it undoes.
    pub undoes: String,
    #[serde(default)]
    pub items: Vec<UndoItem>,
    /// All the undo had to do was done, also what is not named here: the
    /// files of a folder that was merged, and items past those named.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

impl UndoLine {
    /// A line made now for the record `undoes`.
    pub fn new(undoes: &str, items: Vec<UndoItem>, all: bool) -> UndoLine {
        let e = Entry::new(Op::default());
        UndoLine {
            id: e.id,
            ts: e.ts,
            version: e.version,
            op: UNDO.to_string(),
            undoes: undoes.to_string(),
            items,
            all,
        }
    }
}

/// What was undone of a record, from all its undo lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Undone {
    pub all: bool,
    /// Where the items that are back were before the operation.
    pub done: HashSet<PathBuf>,
    /// The folders above those: an item with something of it back.
    above: HashSet<PathBuf>,
    /// Where an item was left, by where it was.
    pub at: HashMap<PathBuf, PathBuf>,
}

impl Undone {
    /// What was at `was` is back.
    pub fn add(&mut self, was: PathBuf) {
        let above = was.ancestors().skip(1);
        self.above.extend(above.map(Path::to_path_buf));
        self.done.insert(was);
    }
}

/// How much of a record, or of an item, is back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Back {
    #[default]
    No,
    Partly,
    Yes,
}

impl Entry {
    /// Where `item` was before the operation (where it was made, for a new
    /// folder or file).
    pub fn original(&self, item: &Item) -> PathBuf {
        let place = self.src.as_ref().or(self.dst.as_ref());
        let dir = item.dir.as_ref().or(place.map(|p| &p.dir));
        under(dir, &item.name)
    }

    /// Where `item` is now as far as the record tells; `None`: not said (the
    /// trash, a delete).
    pub fn current(&self, item: &Item) -> Option<PathBuf> {
        // (an undo may have left it under another name)
        if !self.undone.at.is_empty()
            && let Some(at) = self.undone.at.get(&self.original(item))
        {
            return Some(at.clone());
        }
        let there = self.dst.as_ref().map(|p| &p.dir);
        let here = item.dir.as_ref().or(self.src.as_ref().map(|p| &p.dir));
        let (dir, name) = match self.op {
            Op::Copy => (item.to_dir.as_ref().or(there), &item.name),
            // (a plugin may have renamed what it moved)
            Op::Move => (
                item.to_dir.as_ref().or(there),
                item.to.as_ref().unwrap_or(&item.name),
            ),
            Op::Rename | Op::BatchRename => (item.to_dir.as_ref().or(here), item.to.as_ref()?),
            Op::Mkdir | Op::NewFile => (there, &item.name),
            Op::Chmod | Op::Chown | Op::Restore => (here, &item.name),
            Op::Trash | Op::Delete | Op::Recipe | Op::Purge | Op::Plugin => return None,
        };
        Some(under(Some(dir?), name))
    }

    pub fn item_back(&self, item: &Item) -> Back {
        if !item.did() {
            return Back::No;
        }
        let was = self.original(item);
        if (self.undone.all && item.merged) || self.undone.done.contains(&was) {
            Back::Yes
        } else if self.undone.above.contains(&was) {
            Back::Partly
        } else {
            Back::No
        }
    }

    /// How much of what it did is back.
    pub fn back(&self) -> Back {
        let each = || {
            let did = self.items.iter().filter(|i| i.did());
            did.map(|i| self.item_back(i))
        };
        let all = each().next().is_some() && each().all(|b| b == Back::Yes);
        if all && (self.items_truncated == 0 || self.undone.all) {
            Back::Yes
        } else if each().any(|b| b != Back::No) {
            Back::Partly
        } else {
            Back::No
        }
    }
}

fn under(dir: Option<&Stored>, name: &Stored) -> PathBuf {
    let name = name.os();
    match dir {
        Some(dir) => crate::platform::join_exact(Path::new(&dir.os()), &name),
        None => name.into(),
    }
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Entry {
    /// A record of `op` made now.
    pub fn new(op: Op) -> Entry {
        let now = SystemTime::now();
        let ts = crate::clock::unix_secs(now);
        Entry {
            id: new_id(now),
            ts: crate::failure_log::stamp(ts, crate::clock::local(ts)),
            version: crate::VERSION.to_string(),
            op,
            knows_replaced: true,
            ..Entry::default()
        }
    }

    /// At most [`MAX_ITEMS`] items, chosen as [`named`] does.
    pub fn cap(&mut self) {
        let (named, more) = named(self.items.len(), |i| self.items[i].ok());
        if more > 0 {
            self.items_truncated += more;
            self.items = named
                .into_iter()
                .map(|i| std::mem::take(&mut self.items[i]))
                .collect();
        }
    }

    /// How many items it is about.
    pub fn count(&self) -> usize {
        self.items.len() + self.items_truncated
    }

    /// Something was done: such a record is written.
    /// A run of a plugin's action is one also when it failed.
    pub fn wrote(&self) -> bool {
        self.op == Op::Plugin && !self.items.is_empty() || self.items.iter().any(Item::did)
    }

    pub fn failed_some(&self) -> bool {
        self.items.iter().any(|i| !i.ok())
    }
}

/// Which of `n` items a record names, in their order, and how many it only
/// counts. Where there are more than [`MAX_ITEMS`], half of the room is for
/// those that are not `ok`, so that what went wrong is told, and half for the
/// others, so that what was done is; what one half does not need the other
/// gets.
pub fn named(n: usize, ok: impl Fn(usize) -> bool) -> (Vec<usize>, usize) {
    if n <= MAX_ITEMS {
        return ((0..n).collect(), 0);
    }
    let good = (0..n).filter(|&i| ok(i)).count();
    let mut bad_room = (n - good).min(MAX_ITEMS.saturating_sub(good).max(MAX_ITEMS / 2));
    let mut good_room = MAX_ITEMS - bad_room;
    let has_room = |&i: &usize| {
        let room = if ok(i) { &mut good_room } else { &mut bad_room };
        let has = *room > 0;
        *room -= usize::from(has);
        has
    };
    ((0..n).filter(has_room).collect(), n - MAX_ITEMS)
}

/// What the writing thread still has to look up about an item.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Look {
    #[default]
    No,
    /// Size, time and identity of what is there.
    At(PathBuf),
    /// It was to go: ok when nothing is there, else failed.
    Gone(PathBuf),
}

/// A record on its way to the writing thread.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub entry: Entry,
    /// For each item of the entry, in order; may be shorter.
    pub look: Vec<Look>,
}

impl Draft {
    pub fn add(&mut self, item: Item, look: Look) {
        self.look.resize(self.entry.items.len(), Look::No);
        self.look.push(look);
        self.entry.items.push(item);
    }

    /// The entry with what was looked up, capped; `None`: nothing was done.
    /// `hurry`: hdir ends, the record itself matters more than the identity of
    /// its items. Blocking.
    pub fn finish(self, hurry: &AtomicBool) -> Option<Entry> {
        let Draft { mut entry, look } = self;
        for (item, look) in entry.items.iter_mut().zip(look) {
            match look {
                Look::No => {}
                Look::At(path) if !hurry.load(Ordering::Relaxed) => look_at(item, &path),
                Look::At(_) => {}
                Look::Gone(path) => {
                    let gone = matches!(
                        std::fs::symlink_metadata(&path),
                        Err(e) if e.kind() == io::ErrorKind::NotFound
                    );
                    item.result = if gone { OK } else { FAILED }.to_string();
                }
            }
        }
        if !entry.wrote() {
            return None;
        }
        entry.cap();
        Some(entry)
    }
}

pub fn file(config_dir: &Path) -> PathBuf {
    record_file::folder(config_dir).join(FILE)
}

/// Records from before this are gone at `now`.
fn cutoff(keep_days: u32, now: i64) -> i64 {
    now - i64::from(keep_days) * DAY
}

/// Unique enough: the time, the process and a count.
fn new_id(now: SystemTime) -> String {
    use std::hash::{BuildHasher, RandomState};
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let nanos = now
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let salt = RandomState::new().hash_one((std::process::id(), n));
    format!("{nanos:x}-{:08x}", salt as u32)
}

/// A time as [`Item::mtime`] keeps it.
pub fn nanos(t: SystemTime) -> Option<i64> {
    let since = t.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_nanos()).ok()
}

/// Size, time and identity of what is at `path` (no link followed).
/// Blocking.
pub fn look_at(item: &mut Item, path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    // the counts of a copy are those of a folder
    if !meta.is_dir() {
        (item.files, item.bytes) = (None, None);
    }
    item.size = meta.is_file().then_some(meta.len());
    item.mtime = meta.modified().ok().and_then(nanos);
    if let Ok(id) = crate::permdel::file_id(path, false) {
        (item.dev, item.ino) = (Some(id.0), Some(id.1));
    }
}

/// [`look_at`], with the files and bytes of a folder, unless `stop` ends the
/// count. Blocking.
pub fn count_at(item: &mut Item, path: &Path, stop: &dyn Fn() -> bool) {
    look_at(item, path);
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if !meta.is_dir() {
        // (a link has one too: without, it would be taken for a folder)
        item.size = Some(meta.len());
        return;
    }
    let all = [path.to_path_buf()];
    if let Ok(Some(held)) = crate::fs_ops::measure_cancellable(&all, stop) {
        (item.files, item.bytes) = (Some(held.files), Some(held.bytes));
    }
}

/// The unix seconds of a stamp [`crate::failure_log::stamp`] wrote; `None` for
/// anything else, as a stamp is shown and copied as it is.
pub fn parse_stamp(ts: &str) -> Option<i64> {
    const SHAPE: &[u8] = b"0000-00-00T00:00:00+00:00";
    let fits = |(c, shape): (u8, &u8)| match shape {
        b'0' => c.is_ascii_digit(),
        b'+' => matches!(c, b'+' | b'-'),
        _ => c == *shape,
    };
    if ts.len() != SHAPE.len() || !ts.bytes().zip(SHAPE).all(fits) {
        return None;
    }
    let number = |at: std::ops::Range<usize>| ts.get(at)?.parse::<i64>().ok();
    let wall = civil_to_unix(
        number(0..4)?,
        number(5..7)?,
        number(8..10)?,
        number(11..13)?,
        number(14..16)?,
        number(17..19)?,
    );
    let sign = match ts.get(19..20)? {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    Some(wall - sign * (number(20..22)? * 3600 + number(23..25)? * 60))
}

/// One line of the file, with its line break.
pub fn line(entry: &Entry) -> String {
    json_line(entry)
}

fn json_line(value: &impl Serialize) -> String {
    // (strings, numbers and lists of them: it cannot fail)
    let mut line = serde_json::to_string(value).unwrap_or_default();
    line.push('\n');
    line
}

/// What a line of the file is.
enum Line {
    Entry(Box<Entry>),
    Undo(Box<UndoLine>),
    /// A sound line that is not listed: an operation this version does not
    /// know.
    Other,
    Damaged,
}

/// The time on the line, if it tells one.
fn time_on(line: &[u8]) -> Option<i64> {
    #[derive(Deserialize)]
    struct Stamp {
        ts: String,
    }
    parse_stamp(&serde_json::from_slice::<Stamp>(line).ok()?.ts)
}

fn read_line(line: &str) -> Line {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return Line::Damaged;
    };
    let Some(op) = value.get("op").and_then(|op| op.as_str()) else {
        return Line::Damaged;
    };
    if op == UNDO {
        // (one that cannot be read may be another version's)
        return serde_json::from_value(value).map_or(Line::Other, |l| Line::Undo(Box::new(l)));
    }
    if serde_json::from_value::<Op>(op.into()).is_err() {
        return Line::Other;
    }
    match serde_json::from_value::<Entry>(value) {
        Ok(entry) if parse_stamp(&entry.ts).is_some() => Line::Entry(Box::new(entry)),
        _ => Line::Damaged,
    }
}

/// What is kept of `bytes` when the file is cut back: the newest lines that
/// are JSON objects with a sound time, not from before `cutoff`.
pub fn trimmed(bytes: &[u8], cutoff: i64, lines: usize, size: usize) -> Vec<u8> {
    let keep = |l: &[u8]| {
        serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(l).is_ok()
            && time_on(l).is_some_and(|t| t >= cutoff)
    };
    record_file::newest(bytes, keep, lines, size)
}

/// Add `entry`, with other hdir doing the same, and throw away what is too
/// old at `now`. Blocking.
pub fn append(config_dir: &Path, entry: &Entry, keep_days: u32, now: i64) -> io::Result<()> {
    append_with(
        config_dir,
        entry,
        keep_days,
        now,
        LOCK_WAIT,
        &mut Counted::default(),
    )
}

fn append_with(
    config_dir: &Path,
    entry: &Entry,
    keep_days: u32,
    now: i64,
    wait: Duration,
    counted: &mut Counted,
) -> io::Result<()> {
    append_text(config_dir, &line(entry), keep_days, now, wait, counted)
}

fn append_text(
    config_dir: &Path,
    text: &str,
    keep_days: u32,
    now: i64,
    wait: Duration,
    counted: &mut Counted,
) -> io::Result<()> {
    let cutoff = cutoff(keep_days, now);
    // the oldest come first: the first time told is looked at, with a day of
    // slack
    let stale = |file: &mut std::fs::File| {
        use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
        if file.seek(SeekFrom::Start(0)).is_err() {
            return false;
        }
        BufReader::new(file.take(MAX_BYTES))
            .split(b'\n')
            .take(OLDEST_LINES)
            .map_while(Result::ok)
            .find_map(|line| time_on(&line))
            .is_some_and(|t| t < cutoff - DAY)
    };
    let rules = Rules {
        file: FILE,
        lock: LOCK,
        max_lines: MAX_ENTRIES + SLACK,
        max_size: MAX_BYTES,
        max_read: MAX_READ,
        stale: &stale,
        trim: &|bytes| trimmed(bytes, cutoff, MAX_ENTRIES, TRIM_TO),
    };
    record_file::append(config_dir, &rules, text, wait, counted)
}

/// The record as it could be read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// The newest first, at most [`MAX_ENTRIES`].
    pub entries: Vec<Entry>,
    /// Lines that are no entry.
    pub damaged: usize,
    /// What a clear after this look may take.
    pub seen: Snapshot,
    /// Why the file could not be read.
    pub problem: Option<String>,
}

/// The record in `config_dir` not older than `keep_days` at `now`, the newest
/// first. Blocking.
pub fn read_report(config_dir: &Path, keep_days: u32, now: i64) -> Report {
    match record_file::read_text(config_dir, FILE, MAX_READ) {
        Ok((seen, text)) => {
            let cutoff = cutoff(keep_days, now);
            let mut report = Report {
                seen,
                ..Report::default()
            };
            let mut undone: HashMap<String, Undone> = HashMap::new();
            for line in text.lines().rev().filter(|l| !l.trim().is_empty()) {
                match read_line(line) {
                    // (a record's lines may stand before or after its own)
                    Line::Undo(l) => {
                        let of = undone.entry(l.undoes).or_default();
                        of.all |= l.all;
                        for i in l.items {
                            let was = PathBuf::from(i.path.os());
                            match i.at {
                                _ if i.result == OK => of.add(was),
                                // (read from the newest: the first one stands)
                                Some(at) => {
                                    of.at.entry(was).or_insert_with(|| at.os().into());
                                }
                                None => {}
                            }
                        }
                    }
                    Line::Entry(e) => {
                        if report.entries.len() < MAX_ENTRIES
                            && parse_stamp(&e.ts).is_some_and(|t| t >= cutoff)
                        {
                            report.entries.push(*e);
                        }
                    }
                    Line::Other => {}
                    Line::Damaged => report.damaged += 1,
                }
            }
            for e in &mut report.entries {
                e.undone = undone.remove(&e.id).unwrap_or_default();
            }
            report
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Report::default(),
        Err(e) => Report {
            problem: Some(crate::compare_view::sanitize(&e.to_string())),
            ..Report::default()
        },
    }
}

/// Add the line of an undo. Blocking.
pub fn append_undo(config_dir: &Path, line: &UndoLine, keep_days: u32, now: i64) -> io::Result<()> {
    append_text(
        config_dir,
        &json_line(line),
        keep_days,
        now,
        LOCK_WAIT,
        &mut Counted::default(),
    )
}

/// Take the record `id` out, with its undo lines; `false`: it was not there.
/// The files it is about are not touched. Blocking.
pub fn remove(config_dir: &Path, id: &str) -> io::Result<bool> {
    let read = |l: &[u8]| read_line(String::from_utf8_lossy(l).trim_end());
    let remove = |is: &dyn Fn(Line) -> bool| {
        record_file::remove_line(config_dir, FILE, LOCK, |l| is(read(l)))
    };
    let gone = remove(&|l| matches!(l, Line::Entry(e) if e.id == id))?;
    // (one a call)
    while gone && remove(&|l| matches!(l, Line::Undo(u) if u.undoes == id))? {}
    Ok(gone)
}

/// Throw away what was in the file at the look `seen`. Blocking.
pub fn clear_seen(config_dir: &Path, seen: &Snapshot) -> io::Result<bool> {
    let read = |l: &[u8]| read_line(String::from_utf8_lossy(l).trim_end());
    record_file::clear_seen(
        config_dir,
        FILE,
        LOCK,
        seen,
        |l| !matches!(read(l), Line::Damaged),
        // (what this version does not know, another may need)
        |l| matches!(read(l), Line::Other),
    )
}

/// A record on its way to the file: where, what and how long to keep.
type Job = (PathBuf, Draft, u32);

/// Writes records off the UI thread, in order.
#[derive(Default)]
pub struct Writer {
    send: Option<SyncSender<Job>>,
    pending: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    hurry: Arc<AtomicBool>,
}

impl Writer {
    /// Send `draft` to be written; a failure to write says nothing.
    pub fn record(&mut self, config_dir: &Path, draft: Draft, keep_days: u32) {
        if self.send.is_none() {
            let mut counted = Counted::default();
            let hurry = Arc::clone(&self.hurry);
            self.send = record_file::worker(
                "hdir-journal",
                QUEUE,
                &self.pending,
                &self.dropped,
                move |message: Message<Job>| {
                    // (more waiting than [`QUEUE`]: the folder does not answer)
                    let Message::Job((dir, draft, keep_days)) = message else {
                        return;
                    };
                    if let Some(entry) = draft.finish(&hurry) {
                        let now = crate::clock::unix_secs(SystemTime::now());
                        // silent: it never gets in the way of the operation
                        let _ = append_with(&dir, &entry, keep_days, now, LOCK_WAIT, &mut counted);
                    }
                },
            );
        }
        if let Some(send) = &self.send {
            let job = (config_dir.to_path_buf(), draft, keep_days);
            record_file::send(send, job, &self.pending, &self.dropped);
        }
    }

    /// Wait (at most `max`) for what was sent; `false`: not all of it.
    pub fn flush(&self, max: Duration) -> bool {
        wait_for(&self.pending, max)
    }

    /// [`Self::flush`] as hdir ends: once half of `max` is over, files are no
    /// longer looked at (a thousand on a slow drive), so that what was done is
    /// at least written.
    pub fn flush_last(&self, max: Duration) -> bool {
        let done = self.flush(max / 2);
        if !done {
            self.hurry.store(true, Ordering::Relaxed);
        }
        done || self.flush(max / 2)
    }

    /// What is still to be written, for a test to hold the readers up.
    #[cfg(test)]
    pub(crate) fn pending_for_test(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.pending)
    }

    /// [`Self::flush`] for another thread to do.
    pub fn waiter(&self, max: Duration) -> impl FnOnce() + Send + 'static {
        let pending = Arc::clone(&self.pending);
        move || {
            wait_for(&pending, max);
        }
    }
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod journal_tests;
