//! HDIR-505: copy and move between an SFTP panel and a local one
//! (docs/sftp.md sections 4 to 6). Blocking: the job worker's.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::fs_ops::{ConflictAction, OpOutcome, OpReport, Totals};
use crate::job::JobKind;
use crate::job_window::Mark;
use crate::platform::{os_from_bytes, remote_bytes};
use crate::session::{CMD_TIMEOUT, RemoteSession};
use crate::sftp::proto::{Attrs, FAILURE, FSYNC, OpenFlags, POSIX_RENAME, Request};
use crate::sftp::{Answer, Sftp, SftpError};
use crate::sftp_panel::{is_windows_home, join, wire};
use crate::transfer::{Placed, Placing, Received, Side, Stage, TransferCtl, TransferSpec};

/// Folders below the chosen item.
const DEPTH: usize = 200;
/// Entries of one job, all chosen items together.
const ENTRIES: usize = 500_000;
#[cfg(test)]
thread_local! {
    /// [`ENTRIES`] of a test.
    pub(crate) static LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(ENTRIES) };
}

fn entry_limit() -> usize {
    #[cfg(test)]
    return LIMIT.get();
    #[cfg(not(test))]
    ENTRIES
}

/// A link or a junction: a reparse point that stands for another name. A
/// cloud placeholder is a reparse point too and is not one.
#[cfg(any(windows, test))]
fn stands_for_another(tag: u32) -> bool {
    // the "name surrogate" bit
    tag & 0x2000_0000 != 0
}

/// [`takes_home`] of both as the disk has them.
fn local_takes_home(source: &Path, home: &Path) -> bool {
    // the folder of the source, not the source: a link to the home goes as a
    // link
    let (Some(dir), Some(name)) = (source.parent(), source.file_name()) else {
        return true;
    };
    match (fs::canonicalize(dir), fs::canonicalize(home)) {
        (Ok(dir), Ok(home)) => takes_home(&dir.join(name), &home),
        _ => true,
    }
}

/// WRITEs sent before the first answer is waited for.
const WRITES_AHEAD: usize = 8;
/// What removing a part file may take once the job has given up.
const CLEANUP: Duration = Duration::from_secs(5);

const TYPE: u32 = 0o170_000;
const DIR: u32 = 0o040_000;
const FILE: u32 = 0o100_000;
const LINK: u32 = 0o120_000;

pub fn server_to_server_msg() -> &'static str {
    crate::i18n::t(
        "서버끼리는 바로 보낼 수 없음: 이 컴퓨터를 거쳐 두 번에 나눠 복사하세요",
        "Servers cannot send to each other: copy through this computer in two steps",
    )
}

/// Whether a Windows server keeps a file of this name as it is. It says
/// "success" to the others, so nothing else tells.
pub fn windows_can_hold(name: &[u8]) -> bool {
    std::str::from_utf8(name).is_ok_and(|n| {
        !n.contains('/') && n != "." && n != ".." && crate::untar::windows_part_ok(n)
    })
}

/// Whether moving `full` would take the home folder, the root or a drive.
pub fn holds_home(full: &[u8], home: &[u8], windows: bool) -> bool {
    let plain = |p: &[u8]| {
        let mut p = p.to_vec();
        while p.last() == Some(&b'/') {
            p.pop();
        }
        if windows {
            p.make_ascii_lowercase();
        }
        p
    };
    let (full, home) = (plain(full), plain(home));
    let drive = windows && full.len() == 3 && full[2] == b':';
    full.is_empty()
        || drive
        || home
            .strip_prefix(full.as_slice())
            .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
}

/// The same for a source on this computer.
fn takes_home(source: &Path, home: &Path) -> bool {
    source.parent().is_none() || home.starts_with(source)
}

/// Why something does not go on.
enum Halt {
    /// This entry fails; the rest goes on.
    Entry(String),
    /// The chosen item fails as a whole: it cannot be listed.
    Full(String),
    /// The job ends: the connection is gone, or what is there is unknown.
    Job(String),
    Cancelled,
}

impl From<SftpError> for Halt {
    fn from(e: SftpError) -> Halt {
        match e {
            SftpError::Cancelled => Halt::Cancelled,
            SftpError::Disconnected(_) | SftpError::TimedOut | SftpError::Unsure(_) => {
                Halt::Job(e.message())
            }
            e => Halt::Entry(e.message()),
        }
    }
}

impl From<std::io::Error> for Halt {
    fn from(e: std::io::Error) -> Halt {
        Halt::Entry(e.to_string())
    }
}

/// How one chosen item went.
#[derive(Default)]
struct Item {
    /// Entries that could not be copied.
    failed: Vec<String>,
    /// Entries that are not copied by design (links, junctions, pipes).
    left: Vec<String>,
    /// Entries the user (or a name taken meanwhile) kept as they were.
    skipped: usize,
}

impl Item {
    fn whole(&self) -> bool {
        self.failed.is_empty() && self.left.is_empty() && self.skipped == 0
    }
}

fn shown_name(src: &Path) -> String {
    let name = src.file_name().unwrap_or_default().to_string_lossy();
    crate::search_view::clean(&name)
}

/// `lines` with the chosen item they are about in front, where the journal
/// looks for it: they name what they found in it in full.
fn told_of(name: &str, lines: Vec<String>) -> impl Iterator<Item = String> {
    let front = format!("{name}: ");
    (lines.into_iter()).map(move |line| match line.starts_with(&front) {
        true => line,
        false => front.clone() + &line,
    })
}

struct Job<'a> {
    spec: &'a TransferSpec,
    sftp: Sftp,
    windows: bool,
    home: Vec<u8>,
    ctl: &'a mut dyn TransferCtl,
    r: OpReport,
    /// What failed, for the outcome of a job that went to its end.
    failed: Vec<String>,
    /// Entries planned so far.
    count: usize,
    /// Into the server: (folder, folded name) of what this job has put
    /// there.
    written: HashSet<(Vec<u8>, String)>,
    /// From the server: which files this job has put into the destination.
    placed: Vec<down::Id>,
    /// Their names ([`fold`]), for a disk that has no numbers for its files.
    placed_names: HashSet<String>,
}

pub fn run(spec: &TransferSpec, ctl: &mut dyn TransferCtl) -> OpReport {
    let (session, up) = match (&spec.src, &spec.dst) {
        (Side::Local, Side::Remote(s)) => (s, true),
        (Side::Remote(s), Side::Local) => (s, false),
        _ => return OpReport::failed(server_to_server_msg()),
    };
    let sftp = match session.open_sftp_for_job() {
        Ok(c) => c,
        Err(e) => return OpReport::failed(e.message()),
    };
    let mut r = OpReport::failed("");
    r.outcome = OpOutcome::Done;
    let mut job = Job {
        spec,
        sftp,
        windows: is_windows_home(session.sftp_home()),
        home: session.sftp_home().to_vec(),
        ctl,
        r,
        failed: Vec::new(),
        count: 0,
        written: HashSet::new(),
        placed: Vec::new(),
        placed_names: HashSet::new(),
    };
    if up {
        job.up()
    } else {
        job.down(session)
    }
    let Job { mut r, failed, .. } = job;
    if r.outcome == OpOutcome::Done
        && let Some(first) = failed.first()
    {
        let more = failed.len() - 1;
        r.outcome = OpOutcome::Failed(if more == 0 {
            first.clone()
        } else {
            crate::tr!("{first} (외 {more}개)", "{first} (and {more} more)")
        });
    }
    r
}

fn changed_msg() -> String {
    crate::tr!(
        "읽는 동안 파일이 바뀜",
        "The file changed while it was read"
    )
}

fn too_deep_msg() -> String {
    crate::tr!("폴더가 너무 깊음", "The folders are too deep")
}

fn home_msg() -> String {
    crate::tr!(
        "홈 폴더, 루트, 드라이브는 옮길 수 없음",
        "The home folder, the root and a drive cannot be moved"
    )
}

fn linked_msg() -> String {
    crate::tr!(
        "연결된 폴더라 들어가지 않음",
        "A linked folder: not entered"
    )
}

fn many_msg() -> String {
    crate::tr!("항목이 너무 많음", "Too many entries")
}

fn same_folder_msg() -> String {
    crate::tr!(
        "같은 폴더로는 옮길 수 없음",
        "Cannot move into the same folder"
    )
}

/// A name as a disk that does not tell case or composition apart has it. No
/// two disks have the same table: this takes more for the same than any of
/// them (`ς` and `σ`, `ß` and `SS`), and who asks looks at the disk as well.
pub(crate) fn fold(name: &[u8]) -> String {
    use unicode_normalization::UnicodeNormalization;
    let name: String = String::from_utf8_lossy(name).nfc().collect();
    let name = name.to_lowercase().to_uppercase().to_lowercase();
    name.nfc().collect()
}

/// A path of the server, for a text.
fn shown(path: &[u8]) -> String {
    crate::search_view::clean(&String::from_utf8_lossy(path))
}

pub(crate) fn child(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let mut p = dir.to_vec();
    if p.last() != Some(&b'/') {
        p.push(b'/');
    }
    p.extend_from_slice(name);
    p
}

fn kind(a: &Attrs) -> u32 {
    a.mode.unwrap_or(0) & TYPE
}

fn seconds(t: std::io::Result<SystemTime>) -> u32 {
    t.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX))
}

#[cfg(unix)]
fn mode_of(m: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn mode_of(_: &fs::Metadata) -> Option<u32> {
    None
}

impl Job<'_> {
    fn cancelled(&self) -> Result<(), Halt> {
        if self.ctl.is_cancelled() {
            return Err(Halt::Cancelled);
        }
        Ok(())
    }

    /// Where a name is: `None` when it is free.
    fn look(&self, at: &[u8]) -> Result<Option<Attrs>, Halt> {
        match self.sftp.lstat(at, self.ctl.cancel_flag()) {
            Ok(a) => Ok(Some(a)),
            Err(SftpError::NoSuchFile) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether the folder at `at`, as `lstat` showed it, is a plain one. A
    /// Windows junction looks like it; only `FAILURE` to `readlink` tells
    /// (docs/sftp.md section 6).
    fn plain_folder(&self, at: &[u8]) -> Result<bool, Halt> {
        if !self.windows {
            return Ok(true);
        }
        match self.sftp.readlink(at, self.ctl.cancel_flag()) {
            Err(SftpError::Failure { code: FAILURE, .. }) => Ok(true),
            Err(e @ (SftpError::Cancelled | SftpError::Disconnected(_) | SftpError::TimedOut)) => {
                Err(e.into())
            }
            _ => Ok(false),
        }
    }

    /// Record how one chosen item ended; `false`: the job ends.
    fn settle(&mut self, src: PathBuf, item: Item, halt: Option<Halt>) -> bool {
        let name = shown_name(&src);
        let mut item = item;
        match halt {
            Some(Halt::Entry(why) | Halt::Full(why)) => item.failed.push(format!("{name}: {why}")),
            Some(Halt::Job(why)) => {
                self.ctl.on_line(Mark::Failed, &src);
                self.tell(&name, item);
                let why = format!("{name}: {why}");
                self.r.outcome = OpOutcome::Failed(why);
                return false;
            }
            Some(Halt::Cancelled) => {
                self.tell(&name, item);
                self.r.outcome = OpOutcome::Cancelled;
                return false;
            }
            None => {}
        }
        self.r.skipped += item.skipped;
        if item.whole() {
            self.ctl.on_line(Mark::Done, &src);
            self.r.copied += 1;
            self.r.done_sources.push(src.clone());
        } else if item.failed.is_empty() && item.left.is_empty() {
            self.ctl.on_line(Mark::Skipped, &src);
        } else {
            self.ctl.on_line(Mark::Failed, &src);
            self.r.partial += 1;
            self.failed.extend(item.failed.iter().cloned());
            self.r.warnings.extend(item.failed);
            self.r.warnings.extend(told_of(&name, item.left));
        }
        self.ctl.on_item_done(&src);
        true
    }

    /// What an item that was not gone through had to tell.
    fn tell(&mut self, name: &str, item: Item) {
        self.r.skipped += item.skipped;
        self.r.warnings.extend(item.failed);
        self.r.warnings.extend(told_of(name, item.left));
    }

    /// The same for one that was only planned.
    fn tell_planned<T>(&mut self, src: &Path, item: Item, planned: Result<T, Halt>) {
        self.tell(&shown_name(src), item);
        if let Err(Halt::Entry(why) | Halt::Full(why) | Halt::Job(why)) = planned {
            let why = format!("{}: {why}", crate::platform::shown(src));
            self.r.warnings.push(why);
        }
    }

    // ---- into the server ----

    fn up(&mut self) {
        let spec = self.spec;
        let dest = wire(&remote_bytes(spec.dest_dir.as_os_str()), self.windows);
        match self.sftp.stat(&dest, self.ctl.cancel_flag()) {
            Ok(a) if kind(&a) == DIR => {}
            _ => {
                self.r.outcome =
                    OpOutcome::Failed(crate::tr!("대상 폴더 없음", "Destination folder missing"));
                return;
            }
        }
        let is_move = spec.kind == JobKind::Move;
        if is_move && let Err(why) = self.source_is_elsewhere(&dest) {
            self.r.outcome = why;
            return;
        }
        let sources: Vec<PathBuf> = spec.names.iter().map(|n| spec.src_dir.join(n)).collect();
        // all as it was before anything is sent: a move takes only that,
        // and what the job makes is not sent again
        let before: Vec<Option<String>> = sources
            .iter()
            .map(|src| {
                is_move
                    .then(|| crate::transfer::local_stamp(src, self.ctl.cancel_flag()))
                    .flatten()
            })
            .collect();
        let mut plans = Vec::new();
        for (name, src) in spec.names.iter().zip(&sources) {
            let mut item = Item::default();
            let planned = if is_move && dirs::home_dir().is_none_or(|h| local_takes_home(src, &h)) {
                Err(Halt::Entry(home_msg()))
            } else {
                self.plan_local(src, name.clone(), 0, &mut item)
            };
            let stop = matches!(planned, Err(Halt::Cancelled));
            plans.push((item, planned));
            if stop {
                break;
            }
        }
        let bytes = plans
            .iter()
            .filter_map(|(_, p)| p.as_ref().ok())
            .fold(0_u64, |sum, node| sum.saturating_add(local_bytes(node)));
        self.ctl.started(Totals {
            files: spec.names.len() as u64,
            bytes,
        });
        let mut rest = spec.names.iter().zip(sources).zip(before).zip(plans);
        for (((name, src), before), (mut item, planned)) in rest.by_ref() {
            if self.ctl.is_cancelled() {
                self.r.outcome = OpOutcome::Cancelled;
                self.tell_planned(&src, item, planned);
                break;
            }
            self.ctl.on_progress(0, &src);
            let halt = planned
                .and_then(|node| self.send(&src, &node, &dest, 0, &mut item))
                .err();
            if is_move && halt.is_none() && item.whole() {
                let now = crate::transfer::local_stamp(&src, self.ctl.cancel_flag());
                if before.is_none() || now != before {
                    item.left.push(crate::tr!(
                        "원본이 바뀌어 지우지 않음: {}",
                        "Source kept, it has changed: {}",
                        crate::platform::shown(&src)
                    ));
                } else if let Err(e) = crate::transfer::delete_source(spec, name, self.ctl.finder())
                {
                    item.left.push(e);
                }
            }
            if !self.settle(src, item, halt) {
                break;
            }
        }
        for (((_, src), _), (item, planned)) in rest {
            self.tell_planned(&src, item, planned);
        }
    }

    /// `Err` when the server's folder `dest` is the folder the sources are
    /// in (a server that is this computer): a move would trash what it has
    /// just written over them.
    fn source_is_elsewhere(&self, dest: &[u8]) -> Result<(), OpOutcome> {
        let mark = tempfile::Builder::new()
            .prefix(".hdir-mark-")
            .tempfile_in(&self.spec.src_dir)
            .map_err(|e| {
                OpOutcome::Failed(crate::tr!(
                    "원본 폴더에 쓸 수 없어 옮기지 않음: {e}",
                    "Not moved, the source folder cannot be written: {e}"
                ))
            })?;
        self.absent(dest, mark.path())
    }

    /// `Err` when the server's folder `dir` has the file `mark` of this
    /// computer.
    fn absent(&self, dir: &[u8], mark: &Path) -> Result<(), OpOutcome> {
        let name = remote_bytes(mark.file_name().unwrap_or_default());
        match self.sftp.lstat(&child(dir, &name), self.ctl.cancel_flag()) {
            Err(SftpError::NoSuchFile) => Ok(()),
            Ok(_) => Err(OpOutcome::Failed(same_folder_msg())),
            Err(SftpError::Cancelled) => Err(OpOutcome::Cancelled),
            Err(e) => Err(OpOutcome::Failed(e.message())),
        }
    }

    /// What is at `path` and below it, names and kinds, before anything is
    /// sent.
    fn plan_local(
        &mut self,
        path: &Path,
        name: OsString,
        depth: usize,
        item: &mut Item,
    ) -> Result<LocalNode, Halt> {
        self.cancelled()?;
        self.count += 1;
        if self.count > entry_limit() {
            return Err(Halt::Full(many_msg()));
        }
        if depth > DEPTH {
            return Err(Halt::Entry(too_deep_msg()));
        }
        let meta = fs::symlink_metadata(path)?;
        let what = if meta.is_dir() {
            self.ctl.on_progress(0, path);
            self.cancelled()?;
            let mut names: Vec<OsString> = Vec::new();
            for e in fs::read_dir(path)? {
                let e = e?;
                // `._` files are the extended attributes, which are not carried
                if !crate::apple_double::is_companion(&e.path()) {
                    names.push(e.file_name());
                }
            }
            names.sort();
            let mut inside = Vec::new();
            for name in names {
                let below = path.join(&name);
                match self.plan_local(&below, name, depth + 1, item) {
                    Ok(node) => inside.push(node),
                    Err(Halt::Entry(why)) => item
                        .failed
                        .push(format!("{}: {why}", crate::platform::shown(&below))),
                    Err(halt) => return Err(halt),
                }
            }
            Local::Folder(inside)
        } else if meta.is_file() {
            Local::File(meta.len())
        } else if meta.file_type().is_symlink() {
            Local::Link
        } else {
            Local::Special
        };
        Ok(LocalNode { name, what })
    }

    /// Send `node`, which is at `local`, into the server's folder `into`.
    fn send(
        &mut self,
        local: &Path,
        node: &LocalNode,
        into: &[u8],
        depth: usize,
        item: &mut Item,
    ) -> Result<(), Halt> {
        self.cancelled()?;
        let bytes = remote_bytes(&node.name);
        if self.windows && !windows_can_hold(&bytes) {
            return Err(Halt::Entry(crate::tr!(
                "Windows 서버가 그대로 만들 수 없는 이름이라 보내지 않음",
                "Not sent: a Windows server cannot make this name as it is"
            )));
        }
        let at = child(into, &bytes);
        // the server says whether it takes the two names for one
        let written = (into.to_vec(), fold(&bytes));
        if self.written.contains(&written) && self.look(&at)?.is_some() {
            return Err(Halt::Entry(crate::tr!(
                "이 작업이 방금 쓴 파일과 같은 이름이라 보내지 않음(대소문자나 글자 조합만 다름)",
                "Not sent: the same name as a file this job has just written (only letter case or composition differs)"
            )));
        }
        match &node.what {
            Local::Folder(inside) => {
                self.send_folder(local, inside, &at, depth, item)?;
            }
            Local::File(_) => {
                if !self.send_entry(local, into, &at, depth, item, None)? {
                    return Ok(());
                }
            }
            Local::Link => {
                // a target written for this system means nothing elsewhere
                if self.windows || cfg!(windows) {
                    item.left.push(crate::tr!(
                        "링크는 보내지 않음: {}",
                        "A link is not sent: {}",
                        crate::platform::shown(local)
                    ));
                    return Ok(());
                }
                let target = fs::read_link(local)?;
                let target = remote_bytes(target.as_os_str()).into_owned();
                if !self.send_entry(local, into, &at, depth, item, Some(target))? {
                    return Ok(());
                }
            }
            Local::Special => {
                item.left.push(crate::tr!(
                    "특수 파일은 옮기지 않음: {}",
                    "Special files are not moved: {}",
                    crate::platform::shown(local)
                ));
                return Ok(());
            }
        }
        self.written.insert(written);
        Ok(())
    }

    fn send_folder(
        &mut self,
        local: &Path,
        inside: &[LocalNode],
        at: &[u8],
        depth: usize,
        item: &mut Item,
    ) -> Result<(), Halt> {
        let meta = fs::symlink_metadata(local)?;
        let made = match self.look(at)? {
            None => {
                self.sftp.mkdir(at, Some(0o700), self.ctl.cancel_flag())?;
                true
            }
            Some(a) if kind(&a) == DIR => {
                if !self.plain_folder(at)? {
                    return Err(Halt::Entry(linked_msg()));
                }
                false
            }
            Some(a) => {
                let linked = kind(&a) == LINK
                    && matches!(
                        self.sftp.stat(at, self.ctl.cancel_flag()),
                        Ok(a) if kind(&a) == DIR
                    );
                return Err(Halt::Entry(if linked {
                    linked_msg()
                } else {
                    crate::tr!(
                        "파일이 있어 폴더를 만들 수 없음",
                        "A file is in the way of the folder"
                    )
                }));
            }
        };
        for node in inside {
            let path = local.join(&node.name);
            match self.send(&path, node, at, depth + 1, item) {
                Ok(()) => {}
                Err(Halt::Entry(why)) => {
                    item.failed
                        .push(format!("{}: {why}", crate::platform::shown(&path)));
                }
                Err(halt) => return Err(halt),
            }
        }
        // one that was there keeps its own times and rights
        if made {
            let time = seconds(meta.modified());
            let attrs = Attrs {
                mode: mode_of(&meta).filter(|_| !self.windows),
                times: Some((time, time)),
                ..Attrs::default()
            };
            if let Err(e) = self.sftp.setstat(at, &attrs, self.ctl.cancel_flag()) {
                self.warn_attrs(at, e)?;
            }
        }
        Ok(())
    }

    /// Times and rights are not worth failing a copied file over.
    fn warn_attrs(&mut self, at: &[u8], e: SftpError) -> Result<(), Halt> {
        match e.into() {
            Halt::Entry(why) => {
                self.r.warnings.push(crate::tr!(
                    "시각·권한을 옮기지 못함: {}: {why}",
                    "Times and rights not kept: {}: {why}",
                    shown(at)
                ));
                Ok(())
            }
            halt => Err(halt),
        }
    }

    /// A file, or a link with the text `link`: made as a part file beside its
    /// place and renamed there once it is whole.
    fn send_entry(
        &mut self,
        local: &Path,
        into: &[u8],
        at: &[u8],
        depth: usize,
        item: &mut Item,
        link: Option<Vec<u8>>,
    ) -> Result<bool, Halt> {
        let replace = match self.look(at)? {
            None => false,
            Some(a) => {
                let folder = match kind(&a) {
                    DIR => true,
                    LINK => matches!(
                        self.sftp.stat(at, self.ctl.cancel_flag()),
                        Ok(a) if kind(&a) == DIR
                    ),
                    FILE => false,
                    _ => {
                        return Err(Halt::Entry(crate::remote_ops::special_file().into()));
                    }
                };
                if folder {
                    return Err(Halt::Entry(crate::tr!(
                        "폴더가 있어 덮어쓸 수 없음",
                        "A folder is in the way"
                    )));
                }
                match self
                    .ctl
                    .on_conflict(Path::new(&*os_from_bytes(at.to_vec())))
                {
                    ConflictAction::Skip => {
                        item.skipped += 1;
                        return Ok(false);
                    }
                    ConflictAction::Cancel => return Err(Halt::Cancelled),
                    ConflictAction::Overwrite if self.sftp.has(POSIX_RENAME) => true,
                    ConflictAction::Overwrite => {
                        return Err(Halt::Entry(crate::tr!(
                            "이 서버는 파일을 바꿔치기할 수 없음",
                            "This server cannot replace files"
                        )));
                    }
                }
            }
        };
        let random = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let part = child(into, format!(".hdir-part-{random:016x}").as_bytes());
        let made = match &link {
            Some(target) => self
                .sftp
                .symlink(target, &part, self.ctl.cancel_flag())
                .map(|()| None)
                .map_err(Halt::from),
            None => self.write(local, &part).map(Some),
        };
        let size = match made {
            Ok(size) => size,
            Err(halt) => return Err(self.drop_part(&part, halt)),
        };
        if let Err(halt) = self.cancelled() {
            return Err(self.drop_part(&part, halt));
        }
        let renamed = if replace {
            self.sftp.posix_rename(&part, at, self.ctl.cancel_flag())
        } else {
            self.sftp.rename(&part, at, self.ctl.cancel_flag())
        };
        match renamed {
            Ok(()) => {}
            // no answer: look what is there before saying anything
            Err(e @ SftpError::Unsure(_)) => {
                let never = AtomicBool::new(false);
                let there = self.sftp.lstat(at, &never);
                let gone = matches!(self.sftp.lstat(&part, &never), Err(SftpError::NoSuchFile));
                let whole = match (&link, size) {
                    (Some(target), _) => self.sftp.readlink(at, &never).is_ok_and(|t| t == *target),
                    (None, size) => there.is_ok_and(|a| size.is_some_and(|n| a.size == Some(n))),
                };
                if !(gone && whole) {
                    return Err(self.drop_part(&part, e.into()));
                }
            }
            Err(e) => {
                // taken since it was looked at: theirs stays
                let taken = !replace
                    && matches!(e, SftpError::Failure { .. })
                    && matches!(self.look(at), Ok(Some(_)));
                let halt = self.drop_part(&part, e.into());
                if taken && !matches!(halt, Halt::Job(_)) {
                    item.skipped += 1;
                    self.r.warnings.push(crate::tr!(
                        "대상에 같은 이름이 새로 생겨 건너뜀: {}",
                        "Skipped: the same name just appeared in the destination: {}",
                        shown(at)
                    ));
                    return Ok(false);
                }
                return Err(halt);
            }
        }
        self.r.overwritten += usize::from(replace);
        if depth > 0 {
            self.ctl.on_file_done(local);
        }
        Ok(true)
    }

    /// Remove a part file, whatever stopped the job; nothing else.
    fn drop_part(&mut self, part: &[u8], halt: Halt) -> Halt {
        let never = AtomicBool::new(false);
        let gone = self
            .sftp
            .send(Request::Remove { path: part }, &never)
            .and_then(|p| p.wait(CLEANUP, &never));
        if !matches!(gone, Ok(_) | Err(SftpError::NoSuchFile)) {
            self.r.warnings.push(crate::tr!(
                "임시 파일이 남았을 수 있음: {}",
                "A part file may be left: {}",
                shown(part)
            ));
        }
        halt
    }

    /// Write the file `local` to the new file `part`, several requests in
    /// flight; how many bytes.
    fn write(&mut self, local: &Path, part: &[u8]) -> Result<u64, Halt> {
        let mut file = open_plain(local)?;
        let before = file.metadata()?;
        if !before.is_file() {
            return Err(Halt::Entry(changed_msg()));
        }
        let flags = OpenFlags {
            write: true,
            create: true,
            excl: true,
            ..OpenFlags::default()
        };
        let handle = self
            .sftp
            .open(part, flags, Some(0o600), self.ctl.cancel_flag())?;
        let sent = self.fill(&mut file, &handle, local, &before, part);
        let never = AtomicBool::new(false);
        match sent {
            Ok(sent) => {
                self.sftp.close(handle, self.ctl.cancel_flag())?;
                Ok(sent)
            }
            Err(halt) => {
                // Windows removes no open file
                let _ = self
                    .sftp
                    .send(
                        Request::Close {
                            handle: handle.bytes(),
                        },
                        &never,
                    )
                    .and_then(|p| p.wait(CLEANUP, &never));
                Err(halt)
            }
        }
    }

    fn fill(
        &mut self,
        file: &mut fs::File,
        handle: &crate::sftp::Handle,
        local: &Path,
        before: &fs::Metadata,
        part: &[u8],
    ) -> Result<u64, Halt> {
        let mut buf = vec![0; self.sftp.max_write()];
        let mut flying = VecDeque::new();
        let mut sent = 0;
        let mut end = false;
        loop {
            while !end && flying.len() < WRITES_AHEAD {
                self.cancelled()?;
                // no further than the size it had: a file that grows would
                // never end
                let want = (before.len() - sent).min(buf.len() as u64) as usize;
                let n = if want == 0 {
                    0
                } else {
                    file.read(&mut buf[..want])?
                };
                if n == 0 {
                    end = true;
                    break;
                }
                let request = Request::Write {
                    handle: handle.bytes(),
                    offset: sent,
                    data: &buf[..n],
                };
                let pending = self.sftp.send(request, self.ctl.cancel_flag())?;
                flying.push_back((n as u64, pending));
                sent += n as u64;
            }
            let Some((n, pending)) = flying.pop_front() else {
                break;
            };
            match pending.wait(CMD_TIMEOUT, self.ctl.cancel_flag())? {
                Answer::Status { .. } => {}
                _ => return Err(SftpError::BadAnswer.into()),
            }
            self.ctl.on_progress(n, local);
        }
        let now = file.metadata()?;
        if sent != before.len()
            || now.len() != before.len()
            || now.modified().ok() != before.modified().ok()
        {
            return Err(Halt::Entry(changed_msg()));
        }
        if self.sftp.has(FSYNC) {
            self.sftp.fsync(handle, self.ctl.cancel_flag())?;
        }
        if self.sftp.fstat(handle, self.ctl.cancel_flag())?.size != Some(sent) {
            return Err(Halt::Entry(crate::tr!(
                "서버에 쓴 크기가 다름",
                "The server has another size than was sent"
            )));
        }
        let time = seconds(before.modified());
        let attrs = Attrs {
            mode: mode_of(before).filter(|_| !self.windows),
            times: Some((time, time)),
            ..Attrs::default()
        };
        if let Err(e) = self.sftp.fsetstat(handle, &attrs, self.ctl.cancel_flag()) {
            self.warn_attrs(part, e)?;
        }
        Ok(sent)
    }
}

/// Open a file to send; a link or a pipe put there since it was looked at is
/// not followed or waited for.
#[cfg(not(windows))]
fn open_plain(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

/// Open a file to send; a link or a junction put there since it was looked at
/// is not followed. A cloud placeholder is a reparse point too and is read.
#[cfg(windows)]
fn open_plain(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
        FILE_FLAG_OPEN_REPARSE_POINT, FileAttributeTagInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };
    let refused = || std::io::Error::other(changed_msg());
    let same = |f: &fs::File| -> std::io::Result<(u32, u32, u32)> {
        // SAFETY: plain data, filled in by the call; a live handle.
        unsafe {
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            if GetFileInformationByHandle(f.as_raw_handle(), &mut info) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok((
                info.dwVolumeSerialNumber,
                info.nFileIndexHigh,
                info.nFileIndexLow,
            ))
        }
    };
    let first = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    // SAFETY: plain data of the size told to the call; a live handle.
    let tag = unsafe {
        let mut info: FILE_ATTRIBUTE_TAG_INFO = std::mem::zeroed();
        let ok = GetFileInformationByHandleEx(
            first.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        );
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        (info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0).then_some(info.ReparseTag)
    };
    match tag {
        None => Ok(first),
        Some(tag) if stands_for_another(tag) => Err(refused()),
        // read through its provider; still the same file, not a link put
        // there between the two opens
        Some(_) => {
            let again = fs::File::open(path)?;
            if same(&again)? != same(&first)? {
                return Err(refused());
            }
            Ok(again)
        }
    }
}

/// An entry of this computer as it was planned.
struct LocalNode {
    name: OsString,
    what: Local,
}

enum Local {
    Folder(Vec<LocalNode>),
    File(u64),
    Link,
    Special,
}

fn local_bytes(node: &LocalNode) -> u64 {
    match &node.what {
        Local::Folder(inside) => inside
            .iter()
            .fold(0, |sum, n| sum.saturating_add(local_bytes(n))),
        Local::File(size) => *size,
        _ => 0,
    }
}

mod down;

#[cfg(test)]
mod tests;
