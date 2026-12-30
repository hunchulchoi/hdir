//! Archive browsing (HDIR-152), the IO layer: reads the entry list of a zip /
//! tar / tar.gz on a worker, extracts entries safely, and plugs the archive
//! into a panel as a read-only [`Vfs`]. The decisions (paths, tree, plan)
//! are in [`crate::archive`].

use crate::job_window::Mark;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::archive::{
    Index, Kind, MAX_ENTRIES, NodeKind, Plan, PlanItem, RawEntry, inner_of, list_entries,
};
use crate::durable::{self, Disk, Unflushed};
use crate::fs_ops::{
    ConflictAction, OpControl, OpOutcome, OpReport, flush_written, missed_warning, rename_noreplace,
};
use crate::loader::Listing;
use crate::platform::rename_replace;
use crate::vfs::Vfs;

mod egg;
mod sevenz;

/// An opened archive file: its entry list is read once (on the first
/// listing, on a loader worker) and kept until the file changes.
#[derive(Debug)]
pub struct ArchiveSession {
    pub path: PathBuf,
    pub kind: Kind,
    /// The kept list; only ever held for a moment.
    cache: Mutex<Option<Cached>>,
    /// Held while the file is read, so two askers do not both read it.
    read_lock: Mutex<()>,
}

#[derive(Debug)]
struct Cached {
    stamp: Option<(u64, Option<SystemTime>)>,
    index: Arc<Index>,
}

impl ArchiveSession {
    pub fn new(path: PathBuf, kind: Kind) -> ArchiveSession {
        ArchiveSession {
            path,
            kind,
            cache: Mutex::new(None),
            read_lock: Mutex::new(()),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Option<Cached>> {
        // the cache is always whole: a poisoned lock is still good to use
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fresh(&self, stamp: &Option<(u64, Option<SystemTime>)>) -> Option<Arc<Index>> {
        let cache = self.cache();
        let c = cache.as_ref()?;
        (stamp.is_some() && c.stamp == *stamp).then(|| Arc::clone(&c.index))
    }

    /// The entry list, read now when it is not cached (blocks: call it off
    /// the UI thread).
    pub fn index(&self) -> Result<Arc<Index>, String> {
        let stamp = fs::metadata(&self.path)
            .ok()
            .map(|m| (m.len(), m.modified().ok()));
        if let Some(i) = self.fresh(&stamp) {
            return Ok(i);
        }
        let _reading = self.read_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = self.fresh(&stamp) {
            return Ok(i); // another asker read it meanwhile
        }
        let index = Arc::new(read_index(
            &self.path,
            self.kind,
            cfg!(windows),
            MAX_ENTRIES,
        )?);
        *self.cache() = Some(Cached {
            stamp,
            index: Arc::clone(&index),
        });
        Ok(index)
    }

    /// The entry list when it is already read; never waits for a read.
    pub fn cached(&self) -> Option<Arc<Index>> {
        self.cache().as_ref().map(|c| Arc::clone(&c.index))
    }

    /// A note about the cached list: entries left out, list cut short.
    /// Never waits for a read in progress.
    pub fn notice(&self) -> Option<String> {
        let index = self.cached()?;
        crate::archive::cut_notice(&index)
    }
}

/// Lists an archive's folders for a panel.
pub struct ArchiveVfs {
    pub session: Arc<ArchiveSession>,
}

impl Vfs for ArchiveVfs {
    fn list(&self, dir: &Path, show_hidden: bool) -> Listing {
        let Some(inner) = inner_of(dir, &self.session.path) else {
            return Err(crate::tr!(
                "압축 파일 밖의 경로: {}",
                "Not inside the archive: {}",
                dir.display()
            ));
        };
        let index = self.session.index()?;
        match list_entries(&index, &inner, show_hidden) {
            Some(rows) => Ok(crate::panel::Listed::new(rows, 0)),
            None => Err(crate::tr!(
                "압축 파일에 없는 폴더: {}",
                "No such folder in the archive: {}",
                dir.display()
            )),
        }
    }
    fn display_path(&self, dir: &Path) -> String {
        dir.to_string_lossy().into_owned()
    }
    fn source_key(&self) -> usize {
        Arc::as_ptr(&self.session) as usize
    }
}

fn read_err(path: &Path, e: impl std::fmt::Display) -> String {
    crate::tr!(
        "압축 파일을 읽을 수 없음: {}: {}",
        "Cannot read the archive: {}: {}",
        path.display(),
        e
    )
}

/// When a zip entry was last changed: a DOS time is the wall clock of the
/// zone it was made in, taken as this machine's.
fn dos_time(d: zip::DateTime) -> Option<SystemTime> {
    if !d.is_valid() {
        return None;
    }
    let wall = crate::clock::civil_to_unix(
        d.year().into(),
        d.month().into(),
        d.day().into(),
        d.hour().into(),
        d.minute().into(),
        d.second().into(),
    );
    u64::try_from(crate::clock::wall_to_unix(wall))
        .ok()
        .and_then(epoch_plus)
}

/// The moment `secs` after the epoch, or `None` when that is out of range.
fn epoch_plus(secs: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_secs(secs))
}

fn zip_raw(e: &zip::read::ZipFileEntry<'_>) -> RawEntry {
    let name = e
        .name()
        .map(|n| n.into_owned())
        .unwrap_or_else(|_| String::from_utf8_lossy(e.name_raw()).into_owned());
    let kind = if e.is_dir() {
        NodeKind::Dir
    } else if e.is_symlink() {
        NodeKind::Link
    } else {
        NodeKind::File
    };
    RawEntry {
        name,
        kind,
        size: e.size(),
        packed: e.compressed_size(),
        mtime: e.last_modified().and_then(dos_time),
        mode: e.unix_mode().unwrap_or(0),
        encrypted: e.encrypted(),
    }
}

fn tar_kind(t: tar::EntryType) -> Option<NodeKind> {
    match t {
        tar::EntryType::Directory => Some(NodeKind::Dir),
        tar::EntryType::Symlink | tar::EntryType::Link => Some(NodeKind::Link),
        tar::EntryType::Regular | tar::EntryType::Continuous | tar::EntryType::GNUSparse => {
            Some(NodeKind::File)
        }
        _ => None,
    }
}

/// Most bytes of a long-name or extended header taken (they are read whole).
const MAX_EXT_HEADER: u64 = 64 * 1024;
/// A tar stream may always grow this big, however small the file.
const STREAM_FLOOR: u64 = 64 << 20;

/// Most bytes a tar stream may produce from a file of `packed` bytes.
fn stream_limit(packed: u64) -> u64 {
    packed
        .saturating_mul(crate::archive::MAX_RATIO)
        .max(STREAM_FLOOR)
}

/// Stops a stream that yields more than `limit` bytes.
struct StreamLimit<R> {
    inner: R,
    limit: u64,
    total: u64,
    /// Set when `limit` stops the stream (a caller may take that as "cut").
    hit: Option<Arc<AtomicBool>>,
}

impl<R: Read> StreamLimit<R> {
    fn new(inner: R, limit: u64) -> Self {
        StreamLimit {
            inner,
            limit,
            total: 0,
            hit: None,
        }
    }

    fn flagged(mut self, hit: Arc<AtomicBool>) -> Self {
        self.hit = Some(hit);
        self
    }
}

impl<R: Read> Read for StreamLimit<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.total = self.total.saturating_add(n as u64);
        if self.total > self.limit {
            if let Some(h) = &self.hit {
                h.store(true, Ordering::SeqCst);
            }
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::t(
                    "압축이 풀린 크기가 비정상적으로 큼 (압축 폭탄?)",
                    "The unpacked size is unreasonably big (zip bomb?)",
                ),
            ));
        }
        Ok(n)
    }
}

/// The tar stream of the file at `path`, with its size limit, and the count of packed
/// bytes taken from the file so far.
fn open_tar(path: &Path, gz: bool) -> Result<(Box<dyn Read>, Arc<AtomicU64>), String> {
    open_tar_with(path, gz, None)
}

/// Open `path` for reading: never blocks on a FIFO swapped in for the
/// archive, and refuses anything but a regular file.
pub fn open_regular(path: &Path) -> Result<File, String> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    };
    #[cfg(not(unix))]
    let file = File::open(path);
    let file = file.map_err(|e| read_err(path, e))?;
    if !file.metadata().map_err(|e| read_err(path, e))?.is_file() {
        return Err(read_err(
            path,
            crate::i18n::t("일반 파일이 아님", "Not a regular file"),
        ));
    }
    Ok(file)
}

/// [`open_tar`] with an extra cap on the unpacked bytes: reaching it sets
/// the flag and ends the stream with an error.
fn open_tar_with(
    path: &Path,
    gz: bool,
    cap: Option<(u64, Arc<AtomicBool>)>,
) -> Result<(Box<dyn Read>, Arc<AtomicU64>), String> {
    let file = open_regular(path)?;
    let len = file.metadata().map_or(0, |m| m.len());
    let packed = Arc::new(AtomicU64::new(0));
    let counted = BufReader::new(Counting {
        inner: file,
        n: Arc::clone(&packed),
    });
    let mut limit = stream_limit(len);
    let mut hit = None;
    if let Some((c, flag)) = cap
        && c < limit
    {
        limit = c;
        hit = Some(flag);
    }
    let r: Box<dyn Read> = if gz {
        let l = StreamLimit::new(flate2::read::GzDecoder::new(counted), limit);
        Box::new(match hit {
            Some(h) => l.flagged(h),
            None => l,
        })
    } else {
        let l = StreamLimit::new(counted, limit);
        Box::new(match hit {
            Some(h) => l.flagged(h),
            None => l,
        })
    };
    Ok((r, packed))
}

impl From<String> for Stop {
    fn from(msg: String) -> Stop {
        Stop::Fatal(msg)
    }
}

/// The text value of a pax record `key`, and whether the records say what
/// this reader cannot follow.
struct Pax {
    path: Option<Vec<u8>>,
}

/// Read the records of a pax extended header (`<len> <key>=<value>\n`).
fn parse_pax(path: &Path, buf: &[u8]) -> Result<Pax, String> {
    let mut out = Pax { path: None };
    let mut rest = buf;
    let malformed = || {
        read_err(
            path,
            crate::i18n::t("PAX 헤더가 잘못됨", "A malformed PAX header"),
        )
    };
    while !rest.is_empty() {
        if rest.iter().all(|b| *b == 0) {
            break; // padding
        }
        // a record we cannot read could hide a size or sparse key after it
        let sp = rest.iter().position(|b| *b == b' ').ok_or_else(malformed)?;
        let len = std::str::from_utf8(&rest[..sp])
            .ok()
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| *n > sp + 1 && *n <= rest.len())
            .ok_or_else(malformed)?;
        let rec = &rest[sp + 1..len];
        rest = &rest[len..];
        let rec = rec.strip_suffix(b"\n").unwrap_or(rec);
        let Some(eq) = rec.iter().position(|b| *b == b'=') else {
            continue;
        };
        let (key, val) = (&rec[..eq], &rec[eq + 1..]);
        if key == b"size" {
            // the data that follows would not be the size its header says
            return Err(read_err(
                path,
                crate::i18n::t(
                    "PAX size 지정은 지원하지 않음",
                    "A PAX size override is not supported",
                ),
            ));
        }
        if key.starts_with(b"GNU.sparse") {
            return Err(read_err(path, sparse_msg()));
        }
        if key == b"path" {
            out.path = Some(val.to_vec());
        }
    }
    Ok(out)
}

fn sparse_msg() -> &'static str {
    crate::i18n::t(
        "GNU sparse tar는 지원하지 않음",
        "GNU sparse tar is not supported",
    )
}

/// Go through the members of a tar stream in raw mode, so that no extension
/// header is read by the tar crate (which would read it whole into memory):
/// long names and pax paths are applied here, to the next member, after a
/// size check. `visit` gets the member's number (extension headers are not
/// members), its path and its data; it returns whether to go on.
fn tar_walk<R: Read, E: From<String>>(
    path: &Path,
    r: R,
    mut visit: impl FnMut(usize, &[u8], &mut tar::Entry<'_, R>) -> Result<bool, E>,
) -> Result<(), E> {
    let mut archive = tar::Archive::new(r);
    let entries = archive
        .entries()
        .map_err(|e| E::from(read_err(path, e)))?
        .raw(true);
    let (mut long_name, mut pax_path): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let mut number = 0;
    for e in entries {
        let mut e = e.map_err(|e| E::from(read_err(path, e)))?;
        let ty = e.header().entry_type();
        match ty {
            tar::EntryType::GNULongName
            | tar::EntryType::GNULongLink
            | tar::EntryType::XHeader
            | tar::EntryType::XGlobalHeader => {
                let size = e.size();
                if size > MAX_EXT_HEADER {
                    return Err(E::from(read_err(
                        path,
                        crate::tr!(
                            "tar의 확장 헤더가 너무 큼 ({}바이트)",
                            "A tar extension header is too big ({} bytes)",
                            size
                        ),
                    )));
                }
                let mut buf = Vec::new();
                (&mut e)
                    .take(size)
                    .read_to_end(&mut buf)
                    .map_err(|e| E::from(read_err(path, e)))?;
                match ty {
                    tar::EntryType::GNULongName => {
                        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
                        buf.truncate(end);
                        long_name = Some(buf);
                    }
                    tar::EntryType::XHeader => pax_path = parse_pax(path, &buf)?.path,
                    _ => {}
                }
                continue;
            }
            // its extension blocks would be taken for members
            tar::EntryType::GNUSparse => {
                return Err(E::from(read_err(path, sparse_msg())));
            }
            _ => {}
        }
        let name = pax_path
            .take()
            .or(long_name.take())
            .unwrap_or_else(|| e.header().path_bytes().into_owned());
        let more = visit(number, &name, &mut e)?;
        number += 1;
        if !more {
            break;
        }
    }
    Ok(())
}

fn tar_index(path: &Path, r: impl Read, idx: &mut Index) -> Result<(), String> {
    tar_walk(path, r, |i, name, e| {
        let Some(kind) = tar_kind(e.header().entry_type()) else {
            return Ok(true);
        };
        let raw = RawEntry {
            name: String::from_utf8_lossy(name).into_owned(),
            kind,
            size: if kind == NodeKind::File { e.size() } else { 0 },
            packed: 0,
            mtime: e.header().mtime().ok().and_then(epoch_plus),
            mode: e.header().mode().unwrap_or(0) & 0o7777,
            encrypted: false,
        };
        Ok(idx.add(i, &raw))
    })
}

/// Read the entry list of the archive at `path`.
pub fn read_index(path: &Path, kind: Kind, windows: bool, cap: usize) -> Result<Index, String> {
    read_index_limits(path, kind, windows, cap, None)
}

/// [`read_index`] that also stops reading a tar stream after `stream_cap`
/// unpacked bytes: the list so far is returned, marked `truncated`.
pub fn read_index_limits(
    path: &Path,
    kind: Kind,
    windows: bool,
    cap: usize,
    stream_cap: Option<u64>,
) -> Result<Index, String> {
    read_into(path, kind, Index::with_cap(windows, cap), stream_cap)
}

/// [`read_index_limits`] into `idx`, which has the limits.
fn read_into(
    path: &Path,
    kind: Kind,
    mut idx: Index,
    stream_cap: Option<u64>,
) -> Result<Index, String> {
    match kind {
        Kind::Zip => {
            let mut file = open_regular(path)?;
            // the whole central directory is parsed: refuse a crazy count first
            if let Some(n) = zip_entry_count(&mut file)
                && n > MAX_ENTRIES as u64
            {
                return Err(crate::tr!(
                    "항목이 너무 많음 ({}개): {}",
                    "Too many entries ({}): {}",
                    n,
                    path.display()
                ));
            }
            let z = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| read_err(path, e))?;
            for i in 0..z.len() {
                let e = z.by_index_data(i).map_err(|e| read_err(path, e))?;
                if !idx.add(i, &zip_raw(&e)) {
                    break;
                }
            }
        }
        Kind::Tar | Kind::TarGz => {
            let hit = Arc::new(AtomicBool::new(false));
            let (r, _) = open_tar_with(
                path,
                kind == Kind::TarGz,
                stream_cap.map(|c| (c, Arc::clone(&hit))),
            )?;
            if let Err(e) = tar_index(path, r, &mut idx) {
                if !hit.load(Ordering::SeqCst) {
                    return Err(e);
                }
                idx.truncated = true;
            }
        }
        Kind::SevenZ => guarded(path, || sevenz::index(path, &mut idx, None))?,
        Kind::Egg => guarded(path, || egg::index(path, &mut idx, None))?,
    }
    Ok(idx)
}

/// A look that must stay short: at most `cap` entries, given up once `stop`
/// says so.
#[derive(Clone, Copy)]
struct Quick<'a> {
    cap: usize,
    stop: &'a dyn Fn() -> bool,
}

/// `f` over an archive: a panic of a library is an error of that archive.
fn guarded<T>(path: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    guarded_as(panicked, path, f)
}

/// [`guarded`] with its own words for what stopped.
fn guarded_as<T>(
    said: fn(&Path) -> String,
    path: &Path,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(|| crate::term::quiet_panic(f)))
        .unwrap_or_else(|_| Err(said(path)))
}

fn not_made(path: &Path) -> String {
    crate::tr!(
        "압축 파일을 만들다가 중단됨: {}",
        "Making the archive stopped: {}",
        path.display()
    )
}

fn panicked(path: &Path) -> String {
    read_err(
        path,
        crate::i18n::t(
            "파일이 잘못되어 읽기가 중단됨",
            "Reading stopped: the file is malformed",
        ),
    )
}

/// Most memory a 7z or EGG may make its reader take.
const MAX_ARCHIVE_MEMORY: u64 = 512 << 20;

/// [`MAX_ARCHIVE_MEMORY`], and on Linux at most half of what is free.
fn memory_limit() -> u64 {
    crate::picture::free_memory()
        .map_or(MAX_ARCHIVE_MEMORY, |free| MAX_ARCHIVE_MEMORY.min(free / 2))
}

fn memory_msg() -> String {
    crate::i18n::t(
        "풀려면 메모리가 너무 많이 필요함",
        "Unpacking it would take too much memory",
    )
    .to_string()
}

fn too_many_msg() -> String {
    crate::i18n::t("항목이 너무 많음", "Too many entries").to_string()
}

fn no_entry_msg() -> String {
    crate::i18n::t("압축 파일에 없는 항목", "No such entry in the archive").to_string()
}

fn not_a_file_msg() -> String {
    crate::i18n::t(
        "폴더나 링크는 열 수 없음",
        "Folders and links cannot be opened",
    )
    .to_string()
}

/// The bytes of the archive at `path` on the disk: of a split EGG, of all
/// its volumes.
pub fn packed_len(path: &Path, kind: Kind) -> Result<u64, String> {
    let files = match kind {
        Kind::Egg => egg::volumes(path)?,
        _ => vec![path.to_path_buf()],
    };
    files.iter().try_fold(0u64, |sum, f| {
        let len = fs::metadata(f).map_err(|e| read_err(f, e))?.len();
        Ok(sum.saturating_add(len))
    })
}

/// A reader that fails once `stop` says so.
struct StopRead<'a, R> {
    inner: R,
    stop: &'a dyn Fn() -> bool,
}

impl<R: Read> Read for StopRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            // not `Interrupted`: copy loops would retry that
            return Err(io::Error::other(cancelled_msg()));
        }
        self.inner.read(buf)
    }
}

/// Most bytes of a zip's central directory that [`read_index_until`] parses.
const MAX_QUICK_DIRECTORY: u64 = 16 << 20;

/// [`read_index`] for a look that must stay short: an error once `stop` says
/// so, and for a zip with more than `cap` entries without parsing them. The
/// tree too holds at most `cap` items, and is cut while read.
pub fn read_index_until(
    path: &Path,
    kind: Kind,
    windows: bool,
    cap: usize,
    stop: &dyn Fn() -> bool,
) -> Result<Index, String> {
    let gave_up = || cancelled_msg().to_string();
    if stop() {
        return Err(gave_up());
    }
    let mut idx = Index::with_caps(windows, cap, cap);
    let idx = match kind {
        Kind::Zip => {
            let mut file = open_regular(path)?;
            let said = zip_eocd_info(&mut file);
            if let Some((entries, bytes)) = said
                && (entries > cap as u64 || bytes > MAX_QUICK_DIRECTORY)
            {
                return Err(read_err(
                    path,
                    crate::i18n::t("항목이 너무 많음", "Too many entries"),
                ));
            }
            let mut idx = read_into(path, kind, idx, None)?;
            // the zip reader keeps one of the entries of a name
            idx.lost |= !idx.truncated && said.is_none_or(|(n, _)| n != idx.seen as u64);
            idx
        }
        Kind::Tar | Kind::TarGz => {
            let (inner, _) = open_tar(path, kind == Kind::TarGz)?;
            tar_index(path, StopRead { inner, stop }, &mut idx)?;
            idx
        }
        Kind::SevenZ => {
            let quick = Some(Quick { cap, stop });
            guarded(path, || sevenz::index(path, &mut idx, quick))?;
            idx
        }
        Kind::Egg => {
            let quick = Some(Quick { cap, stop });
            guarded(path, || egg::index(path, &mut idx, quick))?;
            idx
        }
    };
    if stop() {
        return Err(gave_up());
    }
    Ok(idx)
}

/// How many entries the end of a zip says it has (see [`zip_eocd_info`]).
fn zip_entry_count(f: &mut File) -> Option<u64> {
    zip_eocd_info(f).map(|(entries, _)| entries)
}

/// What the end of a zip says: `(entries, central directory bytes)`, from
/// its last bytes only.
///
/// A zip reader (the `zip` crate) takes the last end record whose comment
/// ends inside the file; a record faked inside a real one's comment, with a
/// comment length that runs past the end, is skipped by it. So every record
/// whose comment fits is looked at and the biggest numbers win: a file is
/// never judged by a small fake. A zip64 sign that cannot be followed (no
/// locator, or no readable record behind it) counts as "huge" (`u64::MAX`),
/// so the callers refuse it.
pub fn zip_eocd_info<R: Read + std::io::Seek>(r: &mut R) -> Option<(u64, u64)> {
    const EOCD: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];
    const LOCATOR: [u8; 4] = [0x50, 0x4b, 0x06, 0x07];
    const RECORD64: [u8; 4] = [0x50, 0x4b, 0x06, 0x06];
    let len = r.seek(SeekFrom::End(0)).ok()?;
    let take = len.min(22 + 65_535 + 20);
    r.seek(SeekFrom::Start(len - take)).ok()?;
    let mut tail = vec![0u8; take as usize];
    r.read_exact(&mut tail).ok()?;
    let mut best: Option<(u64, u64)> = None;
    for at in (0..tail.len().saturating_sub(21)).filter(|&i| tail[i..i + 4] == EOCD) {
        let rec = &tail[at..at + 22];
        let comment = usize::from(u16::from_le_bytes([rec[20], rec[21]]));
        if at + 22 + comment > tail.len() {
            continue; // its comment runs past the end of the file
        }
        let mut entries = u64::from(u16::from_le_bytes([rec[10], rec[11]]));
        let mut size = u64::from(u32::from_le_bytes([rec[12], rec[13], rec[14], rec[15]]));
        // the crate's `may_be_zip64`: entries, directory size or directory
        // offset saturated (the disk numbers play no part in it)
        let offset = u32::from_le_bytes([rec[16], rec[17], rec[18], rec[19]]);
        if entries == 0xffff || size == u64::from(u32::MAX) || offset == u32::MAX {
            // zip64: the locator sits right before the record
            let wide = at
                .checked_sub(20)
                .map(|from| &tail[from..at])
                .filter(|loc| loc[..4] == LOCATOR)
                .and_then(|loc| {
                    let off = u64::from_le_bytes(loc[8..16].try_into().ok()?);
                    r.seek(SeekFrom::Start(off)).ok()?;
                    let mut z = [0u8; 48];
                    r.read_exact(&mut z).ok()?;
                    (z[..4] == RECORD64).then(|| {
                        (
                            u64::from_le_bytes(z[32..40].try_into().unwrap_or([0; 8])),
                            u64::from_le_bytes(z[40..48].try_into().unwrap_or([0; 8])),
                        )
                    })
                });
            match wide {
                Some((e, z)) => (entries, size) = (e, z),
                None if at >= 20 && tail[at - 20..at - 16] == LOCATOR => {
                    // a locator that leads nowhere
                    (entries, size) = (u64::MAX, u64::MAX);
                }
                None if size == u64::from(u32::MAX) => size = u64::MAX,
                None => {}
            }
        }
        best = Some(best.map_or((entries, size), |(e, z)| (e.max(entries), z.max(size))));
    }
    best
}

/// What an extraction may not do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Free bytes at the destination (None: unknown, not checked).
    pub free_bytes: Option<u64>,
    pub max_ratio: u64,
    /// For 7z and EGG instead of `max_ratio`.
    pub max_ratio_lzma: u64,
    pub ratio_floor: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            free_bytes: None,
            max_ratio: crate::archive::MAX_RATIO,
            max_ratio_lzma: crate::archive::MAX_RATIO_LZMA,
            ratio_floor: crate::archive::RATIO_FLOOR,
        }
    }
}

impl Limits {
    fn ratio_ok(&self, packed: u64, written: u64) -> bool {
        written <= self.ratio_floor || written <= packed.max(1).saturating_mul(self.max_ratio)
    }
}

/// The mode a written file gets: the entry's (or a default) without what the
/// umask takes off, never writable by group or others, always owner-rw.
#[cfg_attr(not(unix), allow(dead_code))]
fn final_mode(entry_mode: u32, umask: u32) -> u32 {
    let base = if entry_mode == 0 { 0o644 } else { entry_mode };
    (base & !umask & 0o755) | 0o600
}

#[cfg(unix)]
static UMASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// Read the process umask once. Call it at startup, before any other thread
/// exists: reading it means setting it and putting it back.
pub fn init_umask() {
    #[cfg(unix)]
    {
        // only once: a later call from a threaded context would briefly
        // leave the process with no umask at all
        if UMASK.get().is_some() {
            return;
        }
        // SAFETY: umask only swaps the process-wide mask and cannot fail.
        let old = unsafe { libc::umask(0) };
        // SAFETY: as above, putting the old mask back.
        unsafe { libc::umask(old) };
        #[allow(clippy::useless_conversion)] // mode_t is u16 on macOS, u32 on Linux
        let _ = UMASK.set(u32::from(old));
    }
}

#[cfg(unix)]
fn umask() -> u32 {
    UMASK.get().copied().unwrap_or(0o022)
}

/// Make one folder, never writable by others whatever the umask says.
pub(crate) fn make_dir_safely(path: &Path) -> io::Result<()> {
    crate::apple_double::spare_new(path)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o755);
    }
    b.create(path)
}

/// Rename a new file into place without replacing anything.
fn rename_new(part: &Path, target: &Path) -> io::Result<()> {
    match rename_noreplace(part, target) {
        // no such rename on this file system: a plain one where nothing is
        Err(e)
            if e.kind() != io::ErrorKind::AlreadyExists
                && fs::symlink_metadata(target)
                    .is_err_and(|m| m.kind() == io::ErrorKind::NotFound) =>
        {
            rename_replace(part, target)
        }
        done => done,
    }
}

/// The entry of `dir` that `name` opens, unless it is spelled just so.
fn spelling_of(dir: &Path, name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    #[cfg(unix)]
    let ino = {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(dir.join(name)).ok()?.ino()
    };
    let lower = |n: &std::ffi::OsStr| n.to_string_lossy().to_lowercase();
    let want = lower(name);
    let mut found = None;
    for e in fs::read_dir(dir).ok()?.flatten() {
        let n = e.file_name();
        if n == name {
            return None;
        }
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::DirEntryExt;
            // also another normalisation of the name (macOS)
            e.ino() == ino
        };
        #[cfg(not(unix))]
        let same = lower(&n) == want;
        // another hard link of that file has another name altogether
        if same && (found.is_none() || lower(&n) == want) {
            found = Some(n);
        }
    }
    found
}

/// Whether `target` is the archive file itself.
fn is_archive_itself(target: &Path, archive: &Path) -> bool {
    target == archive || same_file(target, archive)
}

/// Whether two paths name one file (same device and inode).
#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(a), fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(_: &Path, _: &Path) -> bool {
    false
}

fn encrypted_msg() -> String {
    crate::i18n::t(
        "암호화된 항목은 지원하지 않음",
        "Encrypted entries are not supported",
    )
    .to_string()
}

/// A reader that counts the bytes taken from it (the packed side of a
/// tar.gz).
struct Counting<R> {
    inner: R,
    n: Arc<AtomicU64>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.n.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl<R: Seek> Seek for Counting<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// What the ratio of an entry is held against.
#[derive(Clone)]
enum Basis {
    /// The entry's own packed size (zip).
    Entry(u64),
    /// Everything read from the compressed stream so far (tar.gz).
    Stream(Arc<AtomicU64>),
    /// Not packed (plain tar): nothing to check.
    None,
}

enum Stop {
    Cancelled,
    Fatal(String),
}

/// A file being written: its temp file, removed unless it got into place.
struct Pending {
    part: PathBuf,
    target: PathBuf,
    /// The user let what is at `target` be replaced.
    approved: bool,
    out: Option<File>,
    written: u64,
    placed: bool,
}

impl Drop for Pending {
    fn drop(&mut self) {
        if !self.placed {
            self.out = None;
            let _ = fs::remove_file(&self.part);
        }
    }
}

struct Extractor<'a> {
    dest: &'a Path,
    /// The archive file: never written over.
    archive: &'a Path,
    /// Its other files (the volumes of a split EGG): neither.
    volumes: Vec<PathBuf>,
    ctl: &'a mut dyn OpControl,
    limits: &'a Limits,
    made: HashSet<PathBuf>,
    /// Top-level names and whether everything under them went well.
    tops: Vec<(std::ffi::OsString, bool)>,
    overwritten: usize,
    skipped: usize,
    warnings: Vec<String>,
    /// Bytes written so far.
    total: u64,
    parts: u64,
    disk: Arc<dyn Disk>,
    /// Written and not yet known to be on the disk.
    unflushed: Unflushed,
    /// A flush failed, was given up or could not reach a file.
    not_on_disk: bool,
    /// The names in the folders where something was replaced.
    listed: HashMap<PathBuf, HashSet<std::ffi::OsString>>,
}

impl<'a> Extractor<'a> {
    fn new(
        dest: &'a Path,
        archive: &'a Path,
        ctl: &'a mut dyn OpControl,
        limits: &'a Limits,
        plan: &Plan,
    ) -> Self {
        let mut tops: Vec<(std::ffi::OsString, bool)> = Vec::new();
        for it in &plan.items {
            if let Some(first) = it.rel.components().next() {
                let name = first.as_os_str().to_os_string();
                if !tops.iter().any(|(n, _)| *n == name) {
                    tops.push((name, true));
                }
            }
        }
        Extractor {
            dest,
            archive,
            volumes: Vec::new(),
            ctl,
            limits,
            made: HashSet::new(),
            tops,
            overwritten: 0,
            skipped: 0,
            warnings: Vec::new(),
            total: 0,
            parts: 0,
            disk: durable::disk(),
            unflushed: Unflushed::default(),
            not_on_disk: false,
            listed: HashMap::new(),
        }
    }

    /// One entry is left out: counted, said, and its top-level item marked.
    fn skip(&mut self, rel: &Path, why: String) {
        self.ctl.on_line(Mark::Skipped, rel);
        self.skipped += 1;
        self.warnings.push(why);
        if let Some(first) = rel.components().next() {
            let name = first.as_os_str();
            if let Some(t) = self.tops.iter_mut().find(|(n, _)| n == name) {
                t.1 = false;
            }
        }
    }

    /// Make folder `rel` (and its parents) under the destination, refusing to
    /// pass through a link or a file.
    fn ensure_dir(&mut self, rel: &Path) -> Result<(), String> {
        let mut cur = self.dest.to_path_buf();
        for c in rel.components() {
            cur.push(c);
            if self.made.contains(&cur) {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    return Err(crate::tr!(
                        "같은 이름의 파일이나 링크가 있어 폴더를 만들 수 없음: {}",
                        "A file or link of that name is in the way: {}",
                        cur.display()
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    make_dir_safely(&cur).map_err(|e| format!("{}: {e}", cur.display()))?;
                    self.unflushed.folder(&cur);
                }
                Err(e) => return Err(format!("{}: {e}", cur.display())),
            }
            self.made.insert(cur.clone());
        }
        Ok(())
    }

    fn make_dir(&mut self, item: &PlanItem) -> Result<(), Stop> {
        if let Err(e) = self.ensure_dir(&item.rel) {
            self.skip(&item.rel, e);
        }
        self.flush_if_long()
    }

    fn skip_link(&mut self, item: &PlanItem) {
        self.skip(
            &item.rel,
            crate::tr!(
                "링크는 만들지 않고 건너뜀: {}",
                "Links are not made, skipped: {}",
                item.rel.display()
            ),
        );
    }

    fn skip_missing(&mut self, item: &PlanItem) {
        self.skip(
            &item.rel,
            crate::tr!(
                "압축 파일에서 찾지 못함: {}",
                "Not found in the archive: {}",
                item.rel.display()
            ),
        );
    }

    fn skip_encrypted(&mut self, item: &PlanItem) {
        self.skip(
            &item.rel,
            format!("{}: {}", encrypted_msg(), item.rel.display()),
        );
    }

    /// Write one file from `reader` under its planned name, through a temp
    /// file in the same folder, so a stop never leaves half a file.
    fn write_file(
        &mut self,
        item: &PlanItem,
        reader: &mut dyn Read,
        basis: &Basis,
    ) -> Result<(), Stop> {
        let Some(mut file) = self.begin(item)? else {
            return Ok(());
        };
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if self.ctl.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| Stop::Fatal(read_err(&file.target, e)))?;
            if n == 0 {
                return self.end(item, file);
            }
            self.put(item, &mut file, basis, &buf[..n])?;
        }
    }

    /// Open the temp file of a planned file; `None` when it is left out.
    fn begin(&mut self, item: &PlanItem) -> Result<Option<Pending>, Stop> {
        let target = self.dest.join(&item.rel);
        let parent = item.rel.parent().unwrap_or(Path::new(""));
        if let Err(e) = self.ensure_dir(parent) {
            self.skip(&item.rel, e);
            return Ok(None);
        }
        if is_archive_itself(&target, self.archive)
            || self.volumes.iter().any(|v| is_archive_itself(&target, v))
        {
            self.skip(
                &item.rel,
                crate::tr!(
                    "압축 파일 자신이라 건너뜀: {}",
                    "That is the archive itself, skipped: {}",
                    item.rel.display()
                ),
            );
            return Ok(None);
        }
        let mut approved = false;
        match fs::symlink_metadata(&target) {
            Ok(m) if m.is_dir() => {
                self.skip(
                    &item.rel,
                    crate::tr!(
                        "같은 이름의 폴더가 있어 건너뜀: {}",
                        "A folder of that name exists, skipped: {}",
                        item.rel.display()
                    ),
                );
                return Ok(None);
            }
            Ok(_) => {
                if !self.ask(item, &target)? {
                    return Ok(None);
                }
                approved = true;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                self.skip(&item.rel, format!("{}: {e}", target.display()));
                return Ok(None);
            }
        }
        self.parts += 1;
        let dir = target.parent().unwrap_or(self.dest);
        let part = dir.join(format!(".hdir-part-{}-{}", std::process::id(), self.parts));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600); // private while it is being written
        }
        match opts.open(&part) {
            Ok(out) => Ok(Some(Pending {
                part,
                target,
                approved,
                out: Some(out),
                written: 0,
                placed: false,
            })),
            Err(e) => {
                self.skip(&item.rel, format!("{}: {e}", target.display()));
                Ok(None)
            }
        }
    }

    /// The next bytes of a file.
    fn put(
        &mut self,
        item: &PlanItem,
        file: &mut Pending,
        basis: &Basis,
        data: &[u8],
    ) -> Result<(), Stop> {
        if self.ctl.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        let n = data.len() as u64;
        file.written += n;
        self.total += n;
        // sizes in a header are only claims: more than it says, or more
        // than the packed size makes believable, stops it
        if file.written > item.size {
            return Err(Stop::Fatal(crate::tr!(
                "항목이 선언된 크기보다 커서 중단함: {}",
                "Stopped, the entry is bigger than it says: {}",
                item.rel.display()
            )));
        }
        let ok = match basis {
            Basis::Entry(p) => self.limits.ratio_ok(*p, file.written),
            Basis::Stream(p) => self.limits.ratio_ok(p.load(Ordering::Relaxed), self.total),
            Basis::None => true,
        };
        if !ok {
            return Err(Stop::Fatal(crate::tr!(
                "압축률이 너무 높아 중단함 (압축 폭탄?): {}",
                "Stopped, the compression ratio is too high (zip bomb?): {}",
                item.rel.display()
            )));
        }
        let Some(out) = file.out.as_mut() else {
            return Ok(());
        };
        out.write_all(data)
            .map_err(|e| Stop::Fatal(format!("{}: {e}", file.target.display())))?;
        self.ctl.on_progress(n, &file.target);
        Ok(())
    }

    /// Everything of a file is written: time, mode and into place.
    fn end(&mut self, item: &PlanItem, mut file: Pending) -> Result<(), Stop> {
        self.seal(item, &file)?;
        // Windows renames it closed; it was flushed when written
        let held = file.out.take().filter(|_| !cfg!(windows));
        self.commit(item, file, held)
    }

    /// The written temp file gets the time and mode of its entry.
    fn seal(&mut self, item: &PlanItem, file: &Pending) -> Result<(), Stop> {
        let Some(out) = file.out.as_ref() else {
            return Ok(());
        };
        if let Some(t) = item.mtime {
            let _ = out.set_modified(t);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // what the archive says, less the umask, never writable by others
            let _ = out.set_permissions(fs::Permissions::from_mode(final_mode(item.mode, umask())));
        }
        self.disk
            .written(out, &file.target)
            .map_err(|e| Stop::Fatal(format!("{}: {e}", file.target.display())))
    }

    /// Put a sealed temp file at its name; `held` is it, still open.
    fn commit(
        &mut self,
        item: &PlanItem,
        mut file: Pending,
        held: Option<File>,
    ) -> Result<(), Stop> {
        let target = file.target.clone();
        let placed = self.place(item, &file.part, &target, file.approved, held.as_ref())?;
        let Some(replaced) = placed else {
            return Ok(());
        };
        file.placed = true;
        if replaced {
            self.overwritten += 1;
        }
        self.unflushed.file(&target, held.as_ref(), item.size);
        self.ctl.on_file_done(&target);
        self.flush_if_long()
    }

    /// One huge archive: the list does not grow without end.
    fn flush_if_long(&mut self) -> Result<(), Stop> {
        if self.unflushed.len() >= self.disk.within() {
            self.flush()?;
        }
        Ok(())
    }

    /// Whether the user lets what is at `target` be replaced; a no is counted.
    fn ask(&mut self, item: &PlanItem, target: &Path) -> Result<bool, Stop> {
        match self.ctl.on_conflict(target) {
            ConflictAction::Overwrite => Ok(true),
            ConflictAction::Skip => {
                self.ctl.on_line(Mark::Skipped, target);
                self.skipped += 1;
                self.mark_bad(&item.rel);
                Ok(false)
            }
            ConflictAction::Cancel => Err(Stop::Cancelled),
        }
    }

    /// Rename the finished `part` to `target`. What is there is replaced only
    /// once `approved`, and only after `data` got to the drive: a power cut or
    /// a failed rename leaves the old file or the new one.
    /// `Some(replaced)`: in place. `None`: skipped, and the part is left over.
    fn place(
        &mut self,
        item: &PlanItem,
        part: &Path,
        target: &Path,
        mut approved: bool,
        data: Option<&File>,
    ) -> Result<Option<bool>, Stop> {
        let mut spelled = None;
        let done = loop {
            if approved {
                spelled = self.other_spelling(target);
                let flushed = data.map_or(Ok(()), |f| self.disk.before_replace(f, target));
                break flushed.and_then(|()| rename_replace(part, target));
            }
            match rename_new(part, target) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    if !self.ask(item, target)? {
                        return Ok(None);
                    }
                    approved = true;
                }
                done => break done,
            }
        };
        match done {
            Ok(()) => {
                if let Some(old) = spelled {
                    self.respell(&old, target);
                }
                Ok(Some(approved))
            }
            Err(e) => {
                self.skip(&item.rel, format!("{}: {e}", target.display()));
                Ok(None)
            }
        }
    }

    /// Where names ignore case: the name `target` has on the disk, when that
    /// is not the one asked for.
    fn other_spelling(&mut self, target: &Path) -> Option<std::ffi::OsString> {
        let (dir, name) = (target.parent()?, target.file_name()?);
        let names = self.listed.entry(dir.to_path_buf()).or_insert_with(|| {
            fs::read_dir(dir)
                .map(|d| d.flatten().map(|e| e.file_name()).collect())
                .unwrap_or_default()
        });
        if names.contains(name) {
            return None;
        }
        // not listed (or made since): look again
        spelling_of(dir, name)
    }

    /// A rename over `old` keeps its spelling: give the new file the name in
    /// the archive. One rename of the same file; if it fails the old
    /// spelling stays.
    fn respell(&mut self, old: &std::ffi::OsStr, target: &Path) {
        let (Some(dir), Some(name)) = (target.parent(), target.file_name()) else {
            return;
        };
        // never a hard link of the file that was replaced, under another name
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ino = |p: &Path| fs::symlink_metadata(p).map(|m| m.ino()).ok();
            if ino(&dir.join(old)) != ino(target) {
                return;
            }
        }
        if fs::rename(dir.join(old), target).is_ok()
            && let Some(names) = self.listed.get_mut(dir)
        {
            names.remove(old);
            names.insert(name.to_os_string());
        }
    }

    /// Make what was written so far permanent.
    fn flush(&mut self) -> Result<(), Stop> {
        let set = std::mem::take(&mut self.unflushed);
        match flush_written(self.ctl, Arc::clone(&self.disk), set) {
            Ok(missed) => {
                if let Some(w) = missed_warning(&missed) {
                    self.not_on_disk = true;
                    self.warnings.push(w);
                }
                Ok(())
            }
            Err(e) => {
                self.not_on_disk = true;
                Err(e.map_or(Stop::Cancelled, |e| Stop::Fatal(e.to_string())))
            }
        }
    }

    fn mark_bad(&mut self, rel: &Path) {
        if let Some(first) = rel.components().next()
            && let Some(t) = self.tops.iter_mut().find(|(n, _)| n == first.as_os_str())
        {
            t.1 = false;
        }
    }

    fn zip(&mut self, path: &Path, plan: &Plan) -> Result<(), Stop> {
        let file = File::open(path).map_err(|e| Stop::Fatal(read_err(path, e)))?;
        let mut z = zip::ZipArchive::new(BufReader::new(file))
            .map_err(|e| Stop::Fatal(read_err(path, e)))?;
        for item in &plan.items {
            if self.ctl.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            match item.kind {
                NodeKind::Dir => self.make_dir(item)?,
                NodeKind::Link => self.skip_link(item),
                NodeKind::File if item.encrypted => self.skip_encrypted(item),
                NodeKind::File => {
                    let Some(ord) = item.ordinal else { continue };
                    match z.by_index(ord) {
                        Ok(mut f) => self.write_file(item, &mut f, &Basis::Entry(item.packed))?,
                        Err(e) => self.skip(&item.rel, format!("{}: {e}", item.rel.display())),
                    }
                }
            }
        }
        Ok(())
    }

    /// One pass over the stream, writing the wanted entries as they pass.
    fn tar(&mut self, path: &Path, plan: &Plan, gz: bool) -> Result<(), Stop> {
        let mut wanted: HashMap<usize, &PlanItem> = HashMap::new();
        for item in &plan.items {
            match item.kind {
                NodeKind::Dir => self.make_dir(item)?,
                NodeKind::Link => self.skip_link(item),
                NodeKind::File => {
                    if let Some(o) = item.ordinal {
                        wanted.insert(o, item);
                    }
                }
            }
        }
        let (r, packed) = open_tar(path, gz).map_err(Stop::Fatal)?;
        let basis = if gz {
            Basis::Stream(packed)
        } else {
            Basis::None
        };
        self.tar_stream(path, r, wanted, &basis)
    }

    fn tar_stream(
        &mut self,
        path: &Path,
        r: impl Read,
        mut wanted: HashMap<usize, &PlanItem>,
        basis: &Basis,
    ) -> Result<(), Stop> {
        if !wanted.is_empty() {
            tar_walk(path, r, |i, _name, e| {
                if self.ctl.is_cancelled() {
                    return Err(Stop::Cancelled);
                }
                if let Some(item) = wanted.remove(&i) {
                    self.write_file(item, e, basis)?;
                }
                Ok(!wanted.is_empty())
            })?;
        }
        for item in wanted.into_values() {
            self.skip_missing(item);
        }
        Ok(())
    }
}

/// Why `plan` is not started at all.
pub fn check_room(plan: &Plan, limits: &Limits) -> Result<(), String> {
    if plan.overflow {
        return Err(crate::i18n::t(
            "선언된 크기의 합이 너무 커서 풀지 않음",
            "The declared sizes add up to too much, not extracting",
        )
        .into());
    }
    if let Some(free) = limits.free_bytes
        && plan.bytes > free
    {
        return Err(crate::tr!(
            "공간이 부족함 (필요 {}바이트, 남음 {}바이트)",
            "Not enough space ({} bytes needed, {} free)",
            plan.bytes,
            free
        ));
    }
    Ok(())
}

/// Write what `plan` says under `dest`. `made`: the folder `dest` is new,
/// and is made permanent with what is in it.
pub fn extract(
    path: &Path,
    kind: Kind,
    plan: &Plan,
    dest: &Path,
    made: bool,
    ctl: &mut dyn OpControl,
    limits: &Limits,
) -> OpReport {
    if !dest.is_dir() {
        return OpReport::failed(crate::tr!(
            "대상 폴더 없음: {}",
            "Destination folder missing: {}",
            dest.display()
        ));
    }
    if let Err(why) = check_room(plan, limits) {
        return OpReport::failed(why);
    }
    let lzma = Limits {
        max_ratio: limits.max_ratio_lzma,
        ..*limits
    };
    let limits = match kind {
        Kind::SevenZ | Kind::Egg => &lzma,
        _ => limits,
    };
    let mut x = Extractor::new(dest, path, ctl, limits, plan);
    if made {
        x.unflushed.folder(dest);
    }
    for (rel, why) in &plan.refused {
        x.ctl.on_line(Mark::Skipped, rel);
        x.skipped += 1;
        x.warnings.push(why.clone());
    }
    let result = match kind {
        Kind::Zip => x.zip(path, plan),
        Kind::Tar => x.tar(path, plan, false),
        Kind::TarGz => x.tar(path, plan, true),
        Kind::SevenZ | Kind::Egg => catch_unwind(AssertUnwindSafe(|| {
            crate::term::quiet_panic(|| match kind {
                Kind::SevenZ => x.sevenz(path, plan),
                _ => x.egg(path, plan),
            })
        }))
        .unwrap_or_else(|_| Err(Stop::Fatal(panicked(path)))),
    };
    // also after a stop: what is in place stays
    let flushed = x.flush();
    let result = result.and(flushed);
    let outcome = match result {
        Ok(()) => OpOutcome::Done,
        Err(Stop::Cancelled) => OpOutcome::Cancelled,
        Err(Stop::Fatal(msg)) => OpOutcome::Failed(msg),
    };
    let done: Vec<PathBuf> = x
        .tops
        .iter()
        .filter(|(_, ok)| *ok)
        .map(|(n, _)| PathBuf::from(n))
        .collect();
    let mut report = OpReport::failed("");
    report.outcome = outcome;
    report.copied = done.len();
    report.done_sources = done;
    report.overwritten = x.overwritten;
    report.skipped = x.skipped;
    report.warnings = x.warnings;
    report.not_on_disk = x.not_on_disk;
    report
}

/// The error text of an extraction stopped by its flag.
pub fn cancelled_msg() -> String {
    crate::i18n::t("중단됨", "Cancelled").to_string()
}

/// A reader that fails once `flag` is set, so a long read can be given up.
struct CancelRead<'a, R> {
    inner: R,
    flag: &'a AtomicBool,
}

impl<R: Read> Read for CancelRead<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.flag.load(Ordering::Relaxed) {
            // not `Interrupted`: copy loops would retry that
            return Err(io::Error::other(cancelled_msg()));
        }
        self.inner.read(buf)
    }
}

/// Write the first `max_bytes` of entry number `ordinal` to the file `out`.
pub fn extract_head(
    path: &Path,
    kind: Kind,
    ordinal: usize,
    max_bytes: u64,
    out: &Path,
) -> Result<(), String> {
    extract_head_cancellable(path, kind, ordinal, max_bytes, out, &AtomicBool::new(false))
}

/// [`extract_head`] that gives up with [`cancelled_msg`] soon after `cancel`
/// is set (also while a tar is skipped through to the entry).
pub fn extract_head_cancellable(
    path: &Path,
    kind: Kind,
    ordinal: usize,
    max_bytes: u64,
    out: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let not_a_file = not_a_file_msg;
    let write = |r: &mut dyn Read| -> Result<(), String> {
        let mut f = File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
        let mut r = CancelRead {
            inner: r.take(max_bytes),
            flag: cancel,
        };
        io::copy(&mut r, &mut f).map_err(|e| read_err(path, e))?;
        Ok(())
    };
    match kind {
        Kind::Zip => {
            let file = File::open(path).map_err(|e| read_err(path, e))?;
            let mut z =
                zip::ZipArchive::new(BufReader::new(file)).map_err(|e| read_err(path, e))?;
            let raw = z.by_index_data(ordinal).map_err(|e| read_err(path, e))?;
            let raw = zip_raw(&raw);
            if raw.encrypted {
                return Err(encrypted_msg());
            }
            if raw.kind != NodeKind::File {
                return Err(not_a_file());
            }
            let mut f = z.by_index(ordinal).map_err(|e| read_err(path, e))?;
            write(&mut f)
        }
        Kind::Tar | Kind::TarGz => {
            let (r, _) = open_tar(path, kind == Kind::TarGz)?;
            let r = CancelRead {
                inner: r,
                flag: cancel,
            };
            tar_head(path, r, ordinal, &write, &not_a_file)
        }
        Kind::SevenZ => guarded(path, || sevenz::head(path, ordinal, cancel, &write)),
        Kind::Egg => guarded(path, || egg::head(path, ordinal, max_bytes, out, cancel)),
    }
}

fn tar_head(
    path: &Path,
    r: impl Read,
    ordinal: usize,
    write: &dyn Fn(&mut dyn Read) -> Result<(), String>,
    not_a_file: &dyn Fn() -> String,
) -> Result<(), String> {
    let mut found = None;
    tar_walk::<_, String>(path, r, |i, _name, e| {
        if i != ordinal {
            return Ok(true);
        }
        found = Some(
            if tar_kind(e.header().entry_type()) == Some(NodeKind::File) {
                write(e)
            } else {
                Err(not_a_file())
            },
        );
        Ok(false)
    })?;
    found.unwrap_or_else(|| Err(no_entry_msg()))
}

/// Summary of a completed archive creation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackReport {
    pub bytes: u64,
    pub entries: usize,
    pub skipped: usize,
    /// The files that are not whole in it.
    pub changed: ChangedFiles,
    /// Why the archive, which is there, may not be on the disk.
    pub unsure: Option<String>,
}

/// The files whose size changed while they were read, so that the archive has
/// only a part of what they held at the end: the start of a `.tar.gz` source
/// that grew, what was left of a `.zip` source that shrank.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedFiles {
    pub count: usize,
    /// The name of the first, as it is in the archive.
    pub first: String,
}

impl ChangedFiles {
    fn add(&mut self, name: &str) {
        if self.count == 0 {
            self.first = name.to_string();
        }
        self.count += 1;
    }
}

/// No archive can be made: its header already says another size.
fn size_changed(name: &str) -> String {
    crate::tr!(
        "압축 중 파일 크기가 바뀜: {}",
        "File changed size while it was read: {}",
        crate::compare_view::sanitize(name)
    )
}

/// One item collected for packing: its real path on disk and its POSIX archive name.
struct PackItem {
    path: PathBuf,
    name: String,
    is_dir: bool,
}

fn collect_pack_items(
    path: &Path,
    rel: &str,
    cancel: &AtomicBool,
    out: &mut Vec<PackItem>,
    skipped: &mut usize,
) -> Result<bool, String> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    if out.len() >= MAX_ENTRIES {
        return Err(crate::tr!(
            "항목이 너무 많아 압축할 수 없음 (최대 {MAX_ENTRIES}개)",
            "Too many items to archive (max {MAX_ENTRIES})"
        ));
    }
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    let ft = meta.file_type();
    if ft.is_symlink() {
        *skipped += 1;
        return Ok(true);
    }
    if ft.is_dir() {
        out.push(PackItem {
            path: path.to_path_buf(),
            name: rel.to_string(),
            is_dir: true,
        });
        let mut children: Vec<PathBuf> = fs::read_dir(path)
            .map_err(|e| e.to_string())?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        children.sort();
        for child in children {
            // part of the file it is beside, nothing of its own to skip
            if crate::apple_double::is_companion(&child) {
                continue;
            }
            let Some(name) = child.file_name().and_then(|n| n.to_str()) else {
                return Err(crate::i18n::t(
                    "UTF-8이 아닌 파일 이름은 압축할 수 없음",
                    "Cannot archive a non-UTF-8 file name",
                )
                .to_string());
            };
            let child_rel = if rel.is_empty() {
                name.to_string()
            } else {
                format!("{rel}/{name}")
            };
            if !collect_pack_items(&child, &child_rel, cancel, out, skipped)? {
                return Ok(false);
            }
        }
    } else if ft.is_file() {
        out.push(PackItem {
            path: path.to_path_buf(),
            name: rel.to_string(),
            is_dir: false,
        });
    } else {
        *skipped += 1;
    }
    Ok(true)
}

/// Check whether `dest_parent` is the same as or inside any source directory.
/// Uses `dev + ino` on Unix (handles APFS case-insensitivity) and refuses when
/// canonicalize/metadata fails.
fn dest_inside_sources(dest_parent: &Path, sources: &[PathBuf]) -> Result<bool, String> {
    let dest_canon = fs::canonicalize(dest_parent).map_err(|e| {
        crate::tr!(
            "대상 폴더를 확인할 수 없음: {e}",
            "Cannot inspect destination folder: {e}"
        )
    })?;
    for src in sources {
        let src_canon = fs::canonicalize(src).map_err(|e| {
            crate::tr!(
                "원본 경로를 확인할 수 없음: {e}",
                "Cannot inspect source path: {e}"
            )
        })?;
        if !src_canon.is_dir() {
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let src_meta = fs::metadata(&src_canon).map_err(|e| e.to_string())?;
            let (sdev, sino) = (src_meta.dev(), src_meta.ino());
            for anc in dest_canon.ancestors() {
                if let Ok(m) = fs::metadata(anc)
                    && m.dev() == sdev
                    && m.ino() == sino
                {
                    return Ok(true);
                }
            }
        }
        #[cfg(not(unix))]
        {
            if dest_canon.starts_with(&src_canon) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn meta_unix_mode(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        if meta.permissions().readonly() {
            0o444
        } else {
            0o644
        }
    }
}

fn meta_unix_mtime(meta: &fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

struct CancelReader<'a, R> {
    inner: R,
    cancel: &'a AtomicBool,
    cancelled: bool,
    read_bytes: u64,
    /// Told `read_bytes` after each piece.
    on_read: &'a mut dyn FnMut(u64),
}

impl<R: Read> Read for CancelReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                self.cancelled = true;
                // (not `Interrupted`: `io::copy` would try again for ever)
                return Err(io::Error::other("cancelled"));
            }
            match self.inner.read(buf) {
                Ok(n) => {
                    self.read_bytes += n as u64;
                    if n > 0 {
                        (self.on_read)(self.read_bytes);
                    }
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

fn copy_with_cancel<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    cancel: &AtomicBool,
    total: &mut u64,
    on_progress: &mut impl FnMut(u64),
) -> Result<bool, String> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.to_string()),
        };
        if n == 0 {
            return Ok(true);
        }
        writer.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        *total += n as u64;
        on_progress(*total);
    }
}

/// Create a `.zip`, `.tar.gz` or `.7z` archive at `dest` containing `sources`.
///
/// Writes into a temporary file beside `dest`, sets `0o644` permissions on Unix,
/// and atomically renames it into place on completion. Returns `Ok(None)` if
/// `cancel` is set before finishing, leaving no partial archive behind.
/// Symlinks, FIFOs, sockets, and devices are skipped and counted in `PackReport::skipped`.
/// A source that changes size while it is read is named in `PackReport::changed`
/// when the archive can still be made (see [`ChangedFiles`]), and an error otherwise.
pub fn create_archive(
    dest: &Path,
    sources: &[PathBuf],
    kind: Kind,
    overwrite: bool,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&str, u64),
) -> Result<Option<PackReport>, String> {
    if !matches!(kind, Kind::Zip | Kind::TarGz | Kind::SevenZ) {
        return Err(crate::i18n::t(
            "지원하지 않는 압축 형식 (.zip, .tar.gz, .7z만 가능)",
            "Unsupported archive format (only .zip, .tar.gz or .7z)",
        )
        .to_string());
    }
    if sources.is_empty() {
        return Err(crate::i18n::t("압축할 항목이 없음", "No items to archive").to_string());
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            crate::i18n::t("대상 폴더를 알 수 없음", "Destination folder is missing").to_string()
        })?;
    if dest_inside_sources(parent, sources)? {
        return Err(crate::i18n::t(
            "압축할 폴더 안에는 압축 파일을 만들 수 없음",
            "Cannot create an archive inside a folder being archived",
        )
        .to_string());
    }

    let mut items = Vec::new();
    let mut skipped = 0usize;
    let chosen: HashSet<&Path> = sources.iter().map(PathBuf::as_path).collect();
    for src in sources {
        // one chosen without the file it is beside is meant
        if crate::apple_double::companion_of(src).is_some_and(|x| chosen.contains(x.as_path())) {
            continue;
        }
        let Some(name) = src.file_name().and_then(|n| n.to_str()) else {
            return Err(crate::i18n::t(
                "UTF-8이 아닌 파일 이름은 압축할 수 없음",
                "Cannot archive a non-UTF-8 file name",
            )
            .to_string());
        };
        if !collect_pack_items(src, name, cancel, &mut items, &mut skipped)? {
            return Ok(None);
        }
    }
    if items.is_empty() {
        return Err(crate::tr!(
            "압축할 일반 파일·폴더가 없음 (건너뜀: {skipped}개)",
            "No regular files or folders to archive (skipped: {skipped})"
        ));
    }

    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    let mut written = 0u64;
    let mut entries = 0usize;
    let mut changed = ChangedFiles::default();
    match kind {
        Kind::Zip => {
            let mut zw = zip::ZipWriter::new(tmp.as_file_mut());
            for item in &items {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                if item.is_dir {
                    let meta = fs::symlink_metadata(&item.path).map_err(|e| e.to_string())?;
                    if !meta.file_type().is_dir() {
                        skipped += 1;
                        continue;
                    }
                    let dir_name = if item.name.ends_with('/') {
                        item.name.clone()
                    } else {
                        format!("{}/", item.name)
                    };
                    let opts = zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated)
                        .large_file(true)
                        .unix_permissions(meta_unix_mode(&meta));
                    zw.add_directory(dir_name, opts)
                        .map_err(|e| e.to_string())?;
                    entries += 1;
                } else {
                    let Some(mut f) =
                        crate::platform::open_source(&item.path).map_err(|e| e.to_string())?
                    else {
                        skipped += 1;
                        continue;
                    };
                    let meta = f.metadata().map_err(|e| e.to_string())?;
                    if !meta.is_file() {
                        skipped += 1;
                        continue;
                    }
                    let opts = zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated)
                        .large_file(true)
                        .unix_permissions(meta_unix_mode(&meta));
                    zw.start_file(&item.name, opts).map_err(|e| e.to_string())?;
                    let before = written;
                    let mut prog = |n| on_progress(&item.name, n);
                    if !copy_with_cancel(&mut f, &mut zw, cancel, &mut written, &mut prog)? {
                        return Ok(None);
                    }
                    // (one that grew is stored to its new end)
                    if written - before < meta.len() {
                        changed.add(&item.name);
                    }
                    entries += 1;
                    // an empty file reads nothing, and is still in the archive
                    on_progress(&item.name, written);
                }
            }
            zw.finish().map_err(|e| e.to_string())?;
        }
        Kind::TarGz => {
            let enc =
                flate2::write::GzEncoder::new(tmp.as_file_mut(), flate2::Compression::default());
            let mut tb = tar::Builder::new(enc);
            for item in &items {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                if item.is_dir {
                    let meta = fs::symlink_metadata(&item.path).map_err(|e| e.to_string())?;
                    if !meta.file_type().is_dir() {
                        skipped += 1;
                        continue;
                    }
                    let mut header = tar::Header::new_gnu();
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_size(0);
                    header.set_mode(meta_unix_mode(&meta));
                    header.set_mtime(meta_unix_mtime(&meta));
                    header.set_cksum();
                    tb.append_data(&mut header, &item.name, io::empty())
                        .map_err(|e| e.to_string())?;
                    entries += 1;
                } else {
                    let Some(f) =
                        crate::platform::open_source(&item.path).map_err(|e| e.to_string())?
                    else {
                        skipped += 1;
                        continue;
                    };
                    let meta = f.metadata().map_err(|e| e.to_string())?;
                    if !meta.is_file() {
                        skipped += 1;
                        continue;
                    }
                    let size = meta.len();
                    let mut header = tar::Header::new_gnu();
                    header.set_size(size);
                    header.set_mode(meta_unix_mode(&meta));
                    header.set_mtime(meta_unix_mtime(&meta));
                    header.set_cksum();
                    let mut cr = CancelReader {
                        inner: f.take(size),
                        cancel,
                        cancelled: false,
                        read_bytes: 0,
                        on_read: &mut |n| on_progress(&item.name, written + n),
                    };
                    let res = tb.append_data(&mut header, &item.name, &mut cr);
                    if cr.cancelled {
                        return Ok(None);
                    }
                    res.map_err(|e| e.to_string())?;
                    if cr.read_bytes != size {
                        return Err(size_changed(&item.name));
                    }
                    // one more byte: it grew, and that is not stored
                    let mut f = cr.inner.into_inner();
                    written += size;
                    if matches!(f.read(&mut [0]), Ok(n) if n > 0) {
                        changed.add(&item.name);
                    }
                    entries += 1;
                    on_progress(&item.name, written);
                }
            }
            let enc = tb.into_inner().map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?;
        }
        Kind::SevenZ => {
            let made = guarded_as(not_made, dest, || {
                let out = tmp.as_file_mut();
                sevenz::create(&items, out, cancel, &mut on_progress, &mut skipped)
            })?;
            let Some(made) = made else {
                return Ok(None);
            };
            entries = made;
        }
        Kind::Tar | Kind::Egg => unreachable!(),
    }

    if entries == 0 {
        return Err(crate::tr!(
            "압축할 일반 파일·폴더가 없음 (건너뜀: {skipped}개)",
            "No regular files or folders to archive (skipped: {skipped})"
        ));
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o644))
            .map_err(|e| e.to_string())?;
    }
    // the old archive goes only after the new one got to the drive; on a failure
    // `tmp` is dropped and removes itself
    let disk = durable::disk();
    let unwritten = |e: io::Error| {
        crate::tr!(
            "디스크에 쓰지 못함: {e}",
            "Could not write to the disk: {e}"
        )
    };
    disk.written(tmp.as_file(), dest).map_err(unwritten)?;
    if overwrite {
        disk.before_replace(tmp.as_file(), dest)
            .map_err(unwritten)?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    let file = if overwrite {
        tmp.persist(dest).map_err(|e| e.error.to_string())?
    } else {
        tmp.persist_noclobber(dest)
            .map_err(|e| e.error.to_string())?
    };
    // and its name
    let mut set = Unflushed::default();
    set.file(dest, Some(&file), written);
    // Windows: closed before anything else opens it
    drop(file);
    // the archive is in place: neither a failure nor a cancel from here on
    let unsure = match durable::settle(disk, set, &|| cancel.load(Ordering::Relaxed)) {
        Ok(Some(missed)) => (!missed.is_empty()).then(|| {
            crate::i18n::t(
                "압축 파일을 열 수 없어 디스크에 쓰였는지 확인하지 못함",
                "the archive could not be opened to be written to the disk",
            )
            .to_string()
        }),
        Ok(None) => Some(
            crate::i18n::t(
                "디스크에 쓰기를 멈춤",
                "stopped while writing it to the disk",
            )
            .to_string(),
        ),
        Err(e) => Some(unwritten(e)),
    };
    Ok(Some(PackReport {
        bytes: written,
        entries,
        skipped,
        changed,
        unsure,
    }))
}

#[cfg(test)]
mod tests {
    /// An end-of-central-directory record.
    fn eocd_rec(entries: u16, size: u32, comment: &[u8]) -> Vec<u8> {
        let mut b = vec![0x50, 0x4b, 0x05, 0x06];
        b.extend([0u8; 4]); // disks
        b.extend(entries.to_le_bytes()); // on this disk
        b.extend(entries.to_le_bytes());
        b.extend(size.to_le_bytes());
        b.extend([0u8; 4]); // offset
        b.extend((comment.len() as u16).to_le_bytes());
        b.extend(comment);
        b
    }

    #[test]
    fn the_end_record_gives_entries_and_directory_size() {
        let mut c = std::io::Cursor::new([vec![7u8; 9], eocd_rec(12, 3456, b"hi")].concat());
        assert_eq!(super::zip_eocd_info(&mut c), Some((12, 3456)));
        assert_eq!(
            super::zip_eocd_info(&mut std::io::Cursor::new(vec![1u8; 50])),
            None
        );
    }

    #[test]
    fn a_fake_end_record_in_the_comment_does_not_hide_the_real_one() {
        // the fake claims a comment that runs past the end of the file, so
        // the zip crate skips it; so must we
        let fake = eocd_rec(1, 10, &[]);
        let mut fake_long = fake.clone();
        let n = fake_long.len();
        fake_long[n - 2..].copy_from_slice(&0xffffu16.to_le_bytes());
        let comment = [b"pad pad ".to_vec(), fake_long].concat();
        // the real one: many entries, a huge directory (u16 entries wrap, so
        // use the largest the field holds)
        let real = eocd_rec(60_000, 1 << 27, &comment);
        let mut c = std::io::Cursor::new([vec![0u8; 20], real].concat());
        assert_eq!(super::zip_eocd_info(&mut c), Some((60_000, 1 << 27)));
    }

    #[test]
    fn a_fake_that_fits_makes_us_take_the_larger_numbers() {
        // a fake whose comment fits is as valid as the real one to a reader
        // that tries the other: refuse on the biggest claim
        let fake = eocd_rec(1, 10, &[]);
        let real = eocd_rec(500, 1 << 27, &fake);
        let mut c = std::io::Cursor::new(real);
        assert_eq!(super::zip_eocd_info(&mut c), Some((500, 1 << 27)));
    }

    #[test]
    fn an_offset_of_all_ones_is_a_zip64_sign_too() {
        // the zip crate reads the zip64 record when entries, size or offset
        // is saturated: entries 5 and size 10 must not be believed then
        let mut z64 = vec![0x50, 0x4b, 0x06, 0x06];
        z64.extend([0u8; 28]);
        z64.extend((1u64 << 40).to_le_bytes()); // entries
        z64.extend((3u64 << 30).to_le_bytes()); // directory size
        z64.extend([0u8; 8]);
        let mut loc = vec![0x50, 0x4b, 0x06, 0x07, 0, 0, 0, 0];
        loc.extend(7u64.to_le_bytes()); // the record sits after 7 junk bytes
        loc.extend([1, 0, 0, 0]);
        let mut eocd = eocd_rec(5, 10, &[]);
        eocd[16..20].copy_from_slice(&u32::MAX.to_le_bytes()); // offset
        let file = [vec![9u8; 7], z64, loc, eocd].concat();
        assert_eq!(
            super::zip_eocd_info(&mut std::io::Cursor::new(file)),
            Some((1 << 40, 3 << 30))
        );
    }

    #[test]
    fn a_zip64_sign_without_a_usable_record_fails_closed() {
        // directory size saturated, no locator before the record
        let mut c = std::io::Cursor::new([vec![0u8; 30], eocd_rec(5, u32::MAX, &[])].concat());
        assert_eq!(super::zip_eocd_info(&mut c), Some((5, u64::MAX)));
        // entry count saturated, no locator: what it says is all we know
        let mut c = std::io::Cursor::new([vec![0u8; 30], eocd_rec(0xffff, 9, &[])].concat());
        assert_eq!(super::zip_eocd_info(&mut c), Some((0xffff, 9)));
        // a locator that points at nothing readable
        let mut loc = vec![0x50, 0x4b, 0x06, 0x07, 0, 0, 0, 0];
        loc.extend(9_999_999u64.to_le_bytes());
        loc.extend([1, 0, 0, 0]);
        let mut c =
            std::io::Cursor::new([vec![0u8; 30], loc, eocd_rec(0xffff, u32::MAX, &[])].concat());
        assert_eq!(super::zip_eocd_info(&mut c), Some((u64::MAX, u64::MAX)));
    }

    use super::*;
    use crate::archive::{NodeKind, plan_extract};
    use crate::fs_ops::{ConflictAction, OpOutcome};
    use std::io::Write;

    /// What a test archive holds.
    pub(super) enum Item<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Link(&'a str, &'a str),
    }

    pub(super) fn zip_with(path: &Path, items: &[Item]) {
        let f = std::fs::File::create(path).unwrap();
        let mut w = zip::ZipWriter::new(f);
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for it in items {
            match it {
                Item::File(n, c) => {
                    w.start_file(*n, o).unwrap();
                    w.write_all(c).unwrap();
                }
                Item::Dir(n) => w.add_directory(*n, o).unwrap(),
                Item::Link(n, t) => w.add_symlink(*n, *t, o).unwrap(),
            }
        }
        w.finish().unwrap();
    }

    /// A tar with names written raw (the Builder refuses `..`).
    fn tar_bytes(items: &[Item]) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        for it in items {
            let mut h = tar::Header::new_gnu();
            let (name, data, kind, link): (&str, &[u8], tar::EntryType, Option<&str>) = match it {
                Item::File(n, c) => (n, c, tar::EntryType::Regular, None),
                Item::Dir(n) => (n, &[], tar::EntryType::Directory, None),
                Item::Link(n, t) => (n, &[], tar::EntryType::Symlink, Some(t)),
            };
            {
                let g = h.as_gnu_mut().unwrap();
                g.name[..name.len()].copy_from_slice(name.as_bytes());
                if let Some(t) = link {
                    g.linkname[..t.len()].copy_from_slice(t.as_bytes());
                }
            }
            h.set_entry_type(kind);
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_mtime(1_700_000_000);
            h.set_cksum();
            b.append(&h, data).unwrap();
        }
        b.into_inner().unwrap()
    }

    pub(super) fn tar_with(path: &Path, items: &[Item]) {
        std::fs::write(path, tar_bytes(items)).unwrap();
    }

    pub(super) fn tgz_with(path: &Path, items: &[Item]) {
        let f = std::fs::File::create(path).unwrap();
        let mut e = flate2::write::GzEncoder::new(f, flate2::Compression::default());
        e.write_all(&tar_bytes(items)).unwrap();
        e.finish().unwrap();
    }

    pub(super) fn make(kind: Kind, path: &Path, items: &[Item]) {
        match kind {
            Kind::Zip => zip_with(path, items),
            Kind::Tar => tar_with(path, items),
            Kind::TarGz => tgz_with(path, items),
            Kind::SevenZ | Kind::Egg => unreachable!("see sevenz_tests, egg_tests"),
        }
    }

    const KINDS: [(Kind, &str); 3] = [
        (Kind::Zip, "a.zip"),
        (Kind::Tar, "a.tar"),
        (Kind::TarGz, "a.tar.gz"),
    ];

    #[derive(Default)]
    pub(super) struct Ctl {
        pub(super) answer: Option<ConflictAction>,
        pub(super) asked: Vec<PathBuf>,
        pub(super) cancel: bool,
        pub(super) bytes: u64,
        pub(super) files: Vec<PathBuf>,
        pub(super) lines: Vec<(Mark, PathBuf)>,
    }

    impl OpControl for Ctl {
        fn on_line(&mut self, mark: Mark, path: &Path) {
            self.lines.push((mark, path.to_path_buf()));
        }
        fn on_progress(&mut self, d: u64, _: &Path) {
            self.bytes += d;
        }
        fn on_file_done(&mut self, p: &Path) {
            self.files.push(p.to_path_buf());
        }
        fn is_cancelled(&self) -> bool {
            self.cancel
        }
        fn on_conflict(&mut self, d: &Path) -> ConflictAction {
            self.asked.push(d.to_path_buf());
            self.answer.unwrap_or(ConflictAction::Cancel)
        }
    }

    fn names_at(idx: &Index, inner: &[&str]) -> Vec<String> {
        let inner: Vec<String> = inner.iter().map(|s| s.to_string()).collect();
        idx.children(&inner).unwrap().keys().cloned().collect()
    }

    fn run(
        arc: &Path,
        kind: Kind,
        inner: &[&str],
        names: &[&str],
        dest: &Path,
        ctl: &mut Ctl,
        limits: &Limits,
    ) -> OpReport {
        let idx = read_index(arc, kind, false, 1000).unwrap();
        let inner: Vec<String> = inner.iter().map(|s| s.to_string()).collect();
        let names: Vec<String> = names.iter().map(|s| s.to_string()).collect();
        let plan = plan_extract(&idx, &inner, &names, false);
        extract(arc, kind, &plan, dest, false, ctl, limits)
    }

    fn sample() -> Vec<Item<'static>> {
        vec![
            Item::File("top 파일.txt", b"top"),
            Item::Dir("docs/"),
            Item::File("docs/it's a.txt", b"quote"),
            Item::File("docs/sub/한글.txt", b"hangul"),
            Item::File("docs/sub/deep/x.bin", &[1, 2, 3]),
        ]
    }

    /// Merges into the folder already there and skips every file in the way.
    struct Merging(Ctl);

    impl OpControl for Merging {
        fn on_progress(&mut self, d: u64, p: &Path) {
            self.0.on_progress(d, p);
        }
        fn on_line(&mut self, mark: Mark, path: &Path) {
            self.0.on_line(mark, path);
        }
        fn is_cancelled(&self) -> bool {
            false
        }
        fn on_conflict(&mut self, d: &Path) -> ConflictAction {
            if d.ends_with("docs") {
                ConflictAction::Overwrite
            } else {
                ConflictAction::Skip
            }
        }
    }

    #[test]
    fn lines_of_an_extraction_name_what_was_skipped() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let arc = t.path().join(name);
            make(kind, &arc, &sample());
            let dest = t.path().join("out");
            // one file is there already, one has a folder in its place
            fs::create_dir_all(dest.join("docs/it's a.txt")).unwrap();
            fs::write(dest.join("top 파일.txt"), "OLD").unwrap();
            let idx = read_index(&arc, kind, false, 1000).unwrap();
            let names = ["docs".to_string(), "top 파일.txt".to_string()];
            let mut plan = plan_extract(&idx, &[], &names, false);
            plan.refused.push(("not taken".into(), "not taken".into()));
            let mut ctl = Merging(Ctl::default());
            extract(
                &arc,
                kind,
                &plan,
                &dest,
                false,
                &mut ctl,
                &Limits::default(),
            );
            let lines = ctl.0.lines;
            assert_eq!(lines.len(), 3, "{kind:?} {lines:?}");
            assert!(
                lines.iter().all(|l| l.0 == Mark::Skipped),
                "{kind:?} {lines:?}"
            );
            for end in ["not taken", "top 파일.txt", "it's a.txt"] {
                assert!(
                    lines.iter().any(|l| l.1.ends_with(end)),
                    "{kind:?} {end}: {lines:?}"
                );
            }
        }
    }

    #[test]
    fn a_refused_entry_is_a_line_with_its_path_and_keeps_its_reason() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(kind, &p, &[Item::File("a:b 한글.txt", b"x")]);
            let dest = t.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            let idx = read_index(&p, kind, false, 1000).unwrap();
            let names = ["a:b 한글.txt".to_string()];
            let plan = plan_extract(&idx, &[], &names, true);
            let mut ctl = Merging(Ctl::default());
            let report = extract(&p, kind, &plan, &dest, false, &mut ctl, &Limits::default());
            assert_eq!(
                ctl.0.lines,
                [(Mark::Skipped, PathBuf::from("a:b 한글.txt"))],
                "{kind:?}"
            );
            assert!(report.warnings[0].contains("Windows"), "{report:?}");
        }
    }

    #[test]
    fn lists_every_format() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(kind, &p, &sample());
            let idx = read_index(&p, kind, false, 1000).unwrap();
            assert_eq!(
                names_at(&idx, &[]),
                vec!["docs", "top 파일.txt"],
                "{kind:?}"
            );
            assert_eq!(
                names_at(&idx, &["docs"]),
                vec!["it's a.txt", "sub"],
                "{kind:?}"
            );
            let n = idx
                .node(&["docs".into(), "sub".into()], "한글.txt")
                .unwrap();
            assert_eq!((n.kind, n.size), (NodeKind::File, 6), "{kind:?}");
            assert!(!n.encrypted);
            assert_eq!(idx.unsafe_skipped, 0);
        }
    }

    #[test]
    fn listing_has_mtime_where_the_format_keeps_one() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        tar_with(&p, &sample());
        let idx = read_index(&p, Kind::Tar, false, 1000).unwrap();
        let n = idx.node(&[], "top 파일.txt").unwrap();
        let secs = n
            .mtime
            .unwrap()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        assert_eq!(secs, 1_700_000_000);
        let z = t.path().join("a.zip");
        zip_with(&z, &sample());
        let idx = read_index(&z, Kind::Zip, false, 1000).unwrap();
        assert!(idx.node(&[], "top 파일.txt").unwrap().mtime.is_some());
    }

    #[test]
    fn a_zip_time_is_the_local_wall_clock() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let o = zip::write::SimpleFileOptions::default().last_modified_time(
            zip::DateTime::from_date_and_time(2024, 6, 15, 12, 34, 56).unwrap(),
        );
        w.start_file("f", o).unwrap();
        w.write_all(b"x").unwrap();
        w.finish().unwrap();
        let idx = read_index(&p, Kind::Zip, false, 10).unwrap();
        let m = idx.node(&[], "f").unwrap().mtime.unwrap();
        let l = crate::clock::local(crate::clock::unix_secs(m)).unwrap();
        assert_eq!(
            (l.year, l.month, l.day, l.hour, l.minute),
            (2024, 6, 15, 12, 34)
        );
        // and the extracted file carries it
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["f"],
            &dest,
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Done);
        let got = std::fs::metadata(dest.join("f"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(crate::clock::unix_secs(got), crate::clock::unix_secs(m));
    }

    #[test]
    fn names_are_kept_as_text_including_quotes_and_newlines() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(
                kind,
                &p,
                &[
                    Item::File("a \"q\"\nb.txt", b"1"),
                    Item::File("sp ace/한글", b"2"),
                ],
            );
            let idx = read_index(&p, kind, false, 1000).unwrap();
            assert_eq!(
                names_at(&idx, &[]),
                vec!["a \"q\"\nb.txt", "sp ace"],
                "{kind:?}"
            );
        }
    }

    #[test]
    fn a_corrupt_archive_is_an_error_not_a_panic() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            std::fs::write(&p, b"this is not an archive at all").unwrap();
            assert!(read_index(&p, kind, false, 1000).is_err(), "{kind:?}");
        }
        let t = tempfile::tempdir().unwrap();
        assert!(read_index(&t.path().join("none.zip"), Kind::Zip, false, 10).is_err());
    }

    #[test]
    fn zip_names_without_the_utf8_flag_are_cp437() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(
            &p,
            &[Item::File("a_b.txt", b"1"), Item::File("c_d.txt", b"2")],
        );
        // 0x82 is `é` in CP437
        let mut b = std::fs::read(&p).unwrap();
        let mut hits = 0;
        for i in 0..b.len() - 7 {
            if &b[i..i + 7] == b"a_b.txt" {
                b[i + 1] = 0x82;
                hits += 1;
            }
        }
        assert_eq!(hits, 2, "local and central header");
        std::fs::write(&p, b).unwrap();
        let idx = read_index(&p, Kind::Zip, false, 100).unwrap();
        assert_eq!(names_at(&idx, &[]), vec!["aéb.txt", "c_d.txt"]);
    }

    #[test]
    fn zip_names_with_the_utf8_flag_are_utf8() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(&p, &[Item::File("é 한글.txt", b"1")]);
        let idx = read_index(&p, Kind::Zip, false, 100).unwrap();
        assert_eq!(names_at(&idx, &[]), vec!["é 한글.txt"]);
    }

    #[test]
    fn non_utf8_tar_names_are_shown_lossily() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        let mut bytes = tar_bytes(&[Item::File("x_y", b"1")]);
        let at = bytes.windows(3).position(|w| w == b"x_y").unwrap();
        bytes[at + 1] = 0xff;
        // the checksum covers the name
        let sum: u32 = bytes[..512]
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u32::from(*b)
                }
            })
            .sum();
        let field = format!("{sum:06o}\0 ");
        bytes[148..156].copy_from_slice(field.as_bytes());
        std::fs::write(&p, bytes).unwrap();
        let idx = read_index(&p, Kind::Tar, false, 100).unwrap();
        assert_eq!(names_at(&idx, &[]), vec!["x\u{fffd}y"]);
    }

    #[test]
    fn the_entry_cap_cuts_the_list_with_a_notice() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        let files: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
        let items: Vec<Item> = files.iter().map(|n| Item::File(n, b"x")).collect();
        zip_with(&p, &items);
        let idx = read_index(&p, Kind::Zip, false, 4).unwrap();
        assert!(idx.truncated);
        assert_eq!(names_at(&idx, &[]).len(), 4);
    }

    #[test]
    fn session_lists_through_the_vfs_and_caches() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("한글 a.zip");
        zip_with(&p, &sample());
        let s = Arc::new(ArchiveSession::new(p.clone(), Kind::Zip));
        let vfs = ArchiveVfs { session: s.clone() };
        let crate::panel::Listed {
            entries: root,
            skipped,
            ..
        } = vfs.list(&p, true).unwrap();
        assert_eq!(skipped, 0);
        let names: Vec<_> = root.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["..", "docs", "top 파일.txt"]);
        let sub = vfs.list(&p.join("docs").join("sub"), true).unwrap().entries;
        let names: Vec<_> = sub.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["..", "deep", "한글.txt"]);
        assert!(vfs.list(&p.join("nope"), true).is_err());
        assert!(vfs.list(&t.path().join("other"), true).is_err());
        assert!(Arc::ptr_eq(&s.index().unwrap(), &s.index().unwrap()));
        assert_ne!(vfs.source_key(), 0);
    }

    #[test]
    fn session_reads_again_when_the_file_changed() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(&p, &[Item::File("one", b"1")]);
        let s = ArchiveSession::new(p.clone(), Kind::Zip);
        assert_eq!(names_at(&s.index().unwrap(), &[]), vec!["one"]);
        zip_with(&p, &[Item::File("one", b"1"), Item::File("two two", b"22")]);
        assert_eq!(names_at(&s.index().unwrap(), &[]), vec!["one", "two two"]);
    }

    #[test]
    fn session_notice_tells_about_left_out_entries() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        tar_with(&p, &[Item::File("../evil", b"x"), Item::File("ok", b"y")]);
        let s = ArchiveSession::new(p, Kind::Tar);
        assert!(s.notice().is_none(), "nothing read yet");
        s.index().unwrap();
        let n = s.notice().unwrap();
        assert!(n.contains('1'), "{n}");
    }

    #[test]
    fn extracts_a_file_and_a_folder_recursively() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(kind, &p, &sample());
            let dest = t.path().join("out dir");
            std::fs::create_dir(&dest).unwrap();
            let mut ctl = Ctl::default();
            let r = run(
                &p,
                kind,
                &[],
                &["docs", "top 파일.txt"],
                &dest,
                &mut ctl,
                &Limits::default(),
            );
            assert_eq!(r.outcome, OpOutcome::Done, "{kind:?} {r:?}");
            assert_eq!(std::fs::read(dest.join("top 파일.txt")).unwrap(), b"top");
            assert_eq!(
                std::fs::read(dest.join("docs").join("it's a.txt")).unwrap(),
                b"quote"
            );
            assert_eq!(
                std::fs::read(dest.join("docs/sub/한글.txt")).unwrap(),
                b"hangul"
            );
            assert_eq!(
                std::fs::read(dest.join("docs/sub/deep/x.bin")).unwrap(),
                [1, 2, 3]
            );
            assert_eq!(r.copied, 2);
            assert_eq!(ctl.bytes, 3 + 5 + 6 + 3);
            assert_eq!(ctl.files.len(), 4);
            // nothing else was left behind (no temp files)
            let leftovers: Vec<_> = std::fs::read_dir(dest.join("docs"))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert!(
                leftovers.iter().all(|n| !n.contains("part")),
                "{leftovers:?}"
            );
        }
    }

    #[test]
    fn extracts_from_a_folder_inside_the_archive() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(kind, &p, &sample());
            let dest = t.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            let r = run(
                &p,
                kind,
                &["docs"],
                &["sub"],
                &dest,
                &mut Ctl::default(),
                &Limits::default(),
            );
            assert_eq!(r.outcome, OpOutcome::Done, "{kind:?}");
            assert!(dest.join("sub/deep/x.bin").is_file());
            assert!(!dest.join("docs").exists());
        }
    }

    #[test]
    fn empty_folders_are_made() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(&p, &[Item::Dir("empty/")]);
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["empty"],
            &dest,
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(dest.join("empty").is_dir());
    }

    #[test]
    fn zip_slip_names_never_reach_the_disk() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let dir = t.path().join("w");
            std::fs::create_dir(&dir).unwrap();
            let p = dir.join(name);
            make(
                kind,
                &p,
                &[
                    Item::File("../evil.txt", b"x"),
                    Item::File("a/../../evil2.txt", b"x"),
                    Item::File("/abs-evil.txt", b"x"),
                    Item::File("ok.txt", b"fine"),
                ],
            );
            let idx = read_index(&p, kind, false, 100).unwrap();
            assert_eq!(names_at(&idx, &[]), vec!["ok.txt"], "{kind:?}");
            assert_eq!(idx.unsafe_skipped, 3, "{kind:?}");
            let dest = dir.join("out");
            std::fs::create_dir(&dest).unwrap();
            let r = run(
                &p,
                kind,
                &[],
                &["ok.txt", "..", "evil.txt"],
                &dest,
                &mut Ctl::default(),
                &Limits::default(),
            );
            assert_eq!(r.outcome, OpOutcome::Done);
            assert!(!dir.join("evil.txt").exists());
            assert!(!dir.join("evil2.txt").exists());
            assert!(!t.path().join("evil.txt").exists());
            let got: Vec<_> = std::fs::read_dir(&dest).unwrap().collect();
            assert_eq!(got.len(), 1);
        }
    }

    #[test]
    fn link_entries_are_listed_but_never_made() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(
                kind,
                &p,
                &[Item::Link("lnk", "/etc"), Item::File("real", b"r")],
            );
            let idx = read_index(&p, kind, false, 100).unwrap();
            assert_eq!(
                idx.node(&[], "lnk").unwrap().kind,
                NodeKind::Link,
                "{kind:?}"
            );
            let dest = t.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            let r = run(
                &p,
                kind,
                &[],
                &["lnk", "real"],
                &dest,
                &mut Ctl::default(),
                &Limits::default(),
            );
            assert_eq!(r.outcome, OpOutcome::Done);
            assert_eq!(r.skipped, 1, "{kind:?}");
            assert!(std::fs::symlink_metadata(dest.join("lnk")).is_err());
            assert!(dest.join("real").is_file());
            assert!(!r.warnings.is_empty());
        }
    }

    #[test]
    fn a_link_in_the_archive_is_no_path_through_it() {
        // `lnk` is a link, then `lnk/pwn` arrives: the folder wins, nothing
        // is written outside the destination
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        tar_with(
            &p,
            &[Item::Link("lnk", "../outside"), Item::File("lnk/pwn", b"x")],
        );
        let outside = t.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let r = run(
            &p,
            Kind::Tar,
            &[],
            &["lnk"],
            &dest,
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Done);
        assert!(!outside.join("pwn").exists());
        assert!(dest.join("lnk").join("pwn").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_destination_is_not_written_through() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(
            &p,
            &[Item::File("sub/f.txt", b"x"), Item::File("g.txt", b"y")],
        );
        let outside = t.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("sub")).unwrap();
        // a file name that is a link to somewhere else is replaced, not followed
        let victim = t.path().join("victim.txt");
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, dest.join("g.txt")).unwrap();
        let mut ctl = Ctl {
            answer: Some(ConflictAction::Overwrite),
            ..Ctl::default()
        };
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["sub", "g.txt"],
            &dest,
            &mut ctl,
            &Limits::default(),
        );
        assert!(!outside.join("f.txt").exists());
        assert!(
            !r.warnings.is_empty() || matches!(r.outcome, OpOutcome::Failed(_)),
            "{r:?}"
        );
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep");
        assert!(
            !std::fs::symlink_metadata(dest.join("g.txt"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    /// Set the "encrypted" bit in every header of a zip.
    fn mark_encrypted(path: &Path) {
        let mut b = std::fs::read(path).unwrap();
        let mut i = 0;
        while i + 10 < b.len() {
            if b[i..i + 4] == [0x50, 0x4b, 0x03, 0x04] {
                b[i + 6] |= 1;
            } else if b[i..i + 4] == [0x50, 0x4b, 0x01, 0x02] {
                b[i + 8] |= 1;
            }
            i += 1;
        }
        std::fs::write(path, b).unwrap();
    }

    #[test]
    fn encrypted_entries_are_listed_and_refused() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(
            &p,
            &[
                Item::File("secret.txt", b"shh"),
                Item::File("plain.txt", b"ok"),
            ],
        );
        mark_encrypted(&p);
        let idx = read_index(&p, Kind::Zip, false, 100).unwrap();
        assert!(idx.node(&[], "secret.txt").unwrap().encrypted);
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["secret.txt"],
            &dest,
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert_eq!(r.skipped, 1);
        assert!(
            r.warnings[0].contains("암호화된 항목은 지원하지 않음"),
            "{:?}",
            r.warnings
        );
        assert!(!dest.join("secret.txt").exists());
        let out = t.path().join("v.txt");
        let e = extract_head(&p, Kind::Zip, 0, 100, &out).unwrap_err();
        assert!(e.contains("암호화된 항목은 지원하지 않음"), "{e}");
    }

    #[test]
    fn a_too_good_ratio_is_refused_and_leaves_no_file() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(kind, &p, &[Item::File("bomb.bin", &vec![0u8; 200_000])]);
            let dest = t.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            let strict = Limits {
                free_bytes: None,
                max_ratio: 10,
                ratio_floor: 1000,
                ..Limits::default()
            };
            let r = run(
                &p,
                kind,
                &[],
                &["bomb.bin"],
                &dest,
                &mut Ctl::default(),
                &strict,
            );
            match kind {
                Kind::Tar => assert_eq!(r.outcome, OpOutcome::Done, "plain tar does not pack"),
                _ => {
                    assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{kind:?} {r:?}");
                    assert!(
                        std::fs::read_dir(&dest).unwrap().next().is_none(),
                        "{kind:?}: partial file stays"
                    );
                }
            }
        }
    }

    #[test]
    fn not_enough_free_space_stops_before_writing() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(&p, &[Item::File("a", &[7u8; 100])]);
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let tight = Limits {
            free_bytes: Some(50),
            ..Limits::default()
        };
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["a"],
            &dest,
            &mut Ctl::default(),
            &tight,
        );
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
        assert!(!dest.join("a").exists());
    }

    #[test]
    fn a_missing_destination_fails() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(&p, &[Item::File("a", b"1")]);
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["a"],
            &t.path().join("nope"),
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert!(matches!(r.outcome, OpOutcome::Failed(_)));
    }

    #[test]
    fn an_existing_file_asks_before_it_is_replaced() {
        for (kind, name) in KINDS {
            for (answer, replaced, outcome) in [
                (ConflictAction::Overwrite, true, OpOutcome::Done),
                (ConflictAction::Skip, false, OpOutcome::Done),
                (ConflictAction::Cancel, false, OpOutcome::Cancelled),
            ] {
                let t = tempfile::tempdir().unwrap();
                let p = t.path().join(name);
                make(kind, &p, &[Item::File("f.txt", b"new")]);
                let dest = t.path().join("out");
                std::fs::create_dir(&dest).unwrap();
                std::fs::write(dest.join("f.txt"), "old").unwrap();
                let mut ctl = Ctl {
                    answer: Some(answer),
                    ..Ctl::default()
                };
                let r = run(
                    &p,
                    kind,
                    &[],
                    &["f.txt"],
                    &dest,
                    &mut ctl,
                    &Limits::default(),
                );
                assert_eq!(ctl.asked, vec![dest.join("f.txt")], "{kind:?}");
                assert_eq!(r.outcome, outcome, "{kind:?} {answer:?}");
                let got = std::fs::read_to_string(dest.join("f.txt")).unwrap();
                assert_eq!(
                    got,
                    if replaced { "new" } else { "old" },
                    "{kind:?} {answer:?}"
                );
                assert_eq!(r.overwritten, usize::from(replaced));
            }
        }
    }

    #[test]
    fn cancel_stops_and_leaves_no_partial_file() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        tar_with(
            &p,
            &[Item::File("a", &[1u8; 70_000]), Item::File("b", b"2")],
        );
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let mut ctl = Ctl {
            cancel: true,
            ..Ctl::default()
        };
        let r = run(
            &p,
            Kind::Tar,
            &[],
            &["a", "b"],
            &dest,
            &mut ctl,
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Cancelled);
        assert!(std::fs::read_dir(&dest).unwrap().next().is_none());
    }

    #[test]
    fn head_of_an_entry_is_capped() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(
                kind,
                &p,
                &[
                    Item::File("skip", b"zz"),
                    Item::File("big.txt", b"0123456789abcdef"),
                ],
            );
            let out = t.path().join("out.txt");
            extract_head(&p, kind, 1, 10, &out).unwrap();
            assert_eq!(std::fs::read(&out).unwrap(), b"0123456789", "{kind:?}");
            extract_head(&p, kind, 1, 1000, &out).unwrap();
            assert_eq!(
                std::fs::read(&out).unwrap(),
                b"0123456789abcdef",
                "{kind:?}"
            );
            assert!(extract_head(&p, kind, 9, 10, &out).is_err());
        }
    }

    // ---- review round: limits, hostile archives ----

    /// A tar header block of type `typeflag` that claims `size` bytes.
    fn header_block(typeflag: u8, size: u64) -> Vec<u8> {
        let mut h = tar::Header::new_gnu();
        h.set_path("x").unwrap();
        h.set_size(size.min(0o77_777_777_777));
        h.set_mode(0o644);
        h.set_cksum();
        let mut b = h.as_bytes().to_vec();
        if size > 0o77_777_777_777 {
            // base-256 size field
            b[124] = 0x80;
            b[125..136].fill(0);
            b[128..136].copy_from_slice(&size.to_be_bytes());
        }
        b[156] = typeflag;
        // checksum over the header with the field as spaces
        let sum: u32 = b[..512]
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u32::from(*v)
                }
            })
            .sum();
        let f = format!("{sum:06o}\0 ");
        b[148..156].copy_from_slice(f.as_bytes());
        b
    }

    fn gz(bytes: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn extract_head_stops_when_cancelled_and_runs_when_not() {
        use std::sync::atomic::AtomicBool;
        let t = tempfile::tempdir().unwrap();
        for (kind, name) in KINDS {
            let p = t.path().join(name);
            let big = vec![b'x'; 300_000];
            make(kind, &p, &[Item::File("a", &big), Item::File("b", b"tail")]);
            let out = t.path().join("o.bin");
            let stop = AtomicBool::new(true);
            let e = extract_head_cancellable(&p, kind, 1, 100, &out, &stop).unwrap_err();
            assert!(e.contains(&cancelled_msg()), "{kind:?}: {e}");
            let go = AtomicBool::new(false);
            extract_head_cancellable(&p, kind, 1, 100, &out, &go).unwrap();
            assert_eq!(std::fs::read(&out).unwrap(), b"tail", "{kind:?}");
        }
    }

    #[test]
    fn a_cancel_set_mid_read_stops_a_long_read_early() {
        use std::sync::atomic::AtomicBool;
        /// Hands out 1000-byte chunks, slowly, and counts what it gave.
        struct Slow(Arc<AtomicU64>);
        impl Read for Slow {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                std::thread::sleep(Duration::from_millis(1));
                let n = buf.len().min(1000);
                buf[..n].fill(b'x');
                self.0.fetch_add(n as u64, Ordering::SeqCst);
                Ok(n)
            }
        }
        let given = Arc::new(AtomicU64::new(0));
        let flag = Arc::new(AtomicBool::new(false));
        let (g, f) = (Arc::clone(&given), Arc::clone(&flag));
        let setter = std::thread::spawn(move || {
            // after the first chunk went through
            while g.load(Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            f.store(true, Ordering::SeqCst);
        });
        let mut r = CancelRead {
            inner: Slow(Arc::clone(&given)).take(50_000_000),
            flag: &flag,
        };
        let err = io::copy(&mut r, &mut io::sink()).unwrap_err();
        setter.join().unwrap();
        assert!(err.to_string().contains(&cancelled_msg()), "{err}");
        let got = given.load(Ordering::SeqCst);
        assert!(got > 0 && got < 1_000_000, "stopped early, read {got}");
    }

    #[test]
    fn a_huge_tar_mtime_is_unknown_not_a_panic() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("m.tar");
        let mut h = tar::Header::new_gnu();
        h.set_path("x").unwrap();
        h.set_size(0);
        h.set_mode(0o644);
        let m = &mut h.as_gnu_mut().unwrap().mtime;
        m[0] = 0x80;
        m[1..].fill(0xff);
        h.set_cksum();
        let mut v = h.as_bytes().to_vec();
        v.extend([0u8; 1024]);
        std::fs::write(&p, v).unwrap();
        let s = ArchiveSession::new(p, Kind::Tar);
        let idx = s.index().unwrap();
        assert!(idx.node(&[], "x").unwrap().mtime.is_none());
        // and the session is still usable
        assert!(s.index().is_ok());
    }

    #[test]
    fn a_poisoned_cache_does_not_break_the_session() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(&p, &[Item::File("one", b"1")]);
        let s = Arc::new(ArchiveSession::new(p, Kind::Zip));
        let s2 = Arc::clone(&s);
        let _ = std::thread::spawn(move || {
            let _g = s2.cache.lock().unwrap();
            panic!("poison it");
        })
        .join();
        assert!(s.index().is_ok());
        assert!(s.cached().is_some());
        let _ = s.notice();
    }

    #[test]
    fn peeking_at_the_cache_never_waits_for_a_read() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(&p, &[Item::File("one", b"1")]);
        let s = Arc::new(ArchiveSession::new(p, Kind::Zip));
        let busy = s.read_lock.lock().unwrap(); // a read in progress
        let (tx, rx) = std::sync::mpsc::channel();
        let s2 = Arc::clone(&s);
        std::thread::spawn(move || {
            let _ = tx.send((s2.cached().is_none(), s2.notice().is_none()));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(30));
        drop(busy);
        assert_eq!(got.unwrap(), (true, true));
    }

    #[test]
    fn a_huge_longname_or_pax_header_is_refused_before_it_is_read() {
        for flag in *b"LKxg" {
            // only the header: the claimed 1 GiB never has to exist
            let bytes = header_block(flag, 1 << 30);
            for (kind, name, data) in [
                (Kind::Tar, "a.tar", bytes.clone()),
                (Kind::TarGz, "a.tar.gz", gz(&bytes)),
            ] {
                let t = tempfile::tempdir().unwrap();
                let p = t.path().join(name);
                std::fs::write(&p, data).unwrap();
                let r = read_index(&p, kind, false, 100);
                assert!(r.is_err(), "{flag} {kind:?}");
                let out = t.path().join("o");
                assert!(
                    extract_head(&p, kind, 0, 10, &out).is_err(),
                    "{flag} {kind:?}"
                );
            }
        }
    }

    #[test]
    fn a_streamed_longname_over_the_limit_is_refused_in_a_tgz() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("ln.tar.gz");
        let mut e = flate2::write::GzEncoder::new(
            std::fs::File::create(&p).unwrap(),
            flate2::Compression::fast(),
        );
        let size: u64 = 8 << 20;
        e.write_all(&header_block(b'L', size)).unwrap();
        let chunk = vec![b'a'; 1 << 20];
        for _ in 0..(size >> 20) {
            e.write_all(&chunk).unwrap();
        }
        e.write_all(&header_block(b'0', 0)).unwrap();
        e.write_all(&[0u8; 1024]).unwrap();
        e.finish().unwrap();
        assert!(read_index(&p, Kind::TarGz, false, 100).is_err());
    }

    #[test]
    fn an_ordinary_long_name_still_lists() {
        for (kind, name) in [(Kind::Tar, "a.tar"), (Kind::TarGz, "a.tar.gz")] {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            let long = format!("{}/f.txt", "d".repeat(150));
            // the real Builder writes a longname entry for it
            let mut b = tar::Builder::new(Vec::new());
            let mut h = tar::Header::new_gnu();
            h.set_size(1);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, &long, &b"x"[..]).unwrap();
            let bytes = b.into_inner().unwrap();
            std::fs::write(&p, if kind == Kind::Tar { bytes } else { gz(&bytes) }).unwrap();
            let idx = read_index(&p, kind, false, 100).unwrap();
            assert_eq!(names_at(&idx, &[]), vec!["d".repeat(150)], "{kind:?}");
        }
    }

    #[test]
    fn the_stream_guard_stops_more_bytes_than_allowed() {
        let data = vec![0u8; 5000];
        let mut g = StreamLimit::new(&data[..], 4096);
        let mut out = Vec::new();
        assert!(g.read_to_end(&mut out).is_err());
        let mut g = StreamLimit::new(&data[..], 5000);
        let mut out = Vec::new();
        assert!(g.read_to_end(&mut out).is_ok());
        assert_eq!(out.len(), 5000);
        assert!(stream_limit(10) >= 64 << 20);
        assert_eq!(
            stream_limit(1 << 30),
            (1u64 << 30) * crate::archive::MAX_RATIO
        );
    }

    #[test]
    fn an_entry_bigger_than_its_header_says_is_stopped() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().to_path_buf();
        let plan = Plan::default();
        let mut ctl = Ctl::default();
        let limits = Limits::default();
        let arc = t.path().join("none.zip");
        let mut x = Extractor::new(&dest, &arc, &mut ctl, &limits, &plan);
        let item = PlanItem {
            ordinal: Some(0),
            rel: PathBuf::from("f.txt"),
            kind: NodeKind::File,
            size: 5,
            packed: 5,
            encrypted: false,
            mtime: None,
            mode: 0,
        };
        let mut data: &[u8] = b"0123456789";
        let r = x.write_file(&item, &mut data, &Basis::None);
        assert!(matches!(r, Err(Stop::Fatal(_))));
        let left: Vec<_> = std::fs::read_dir(&dest).unwrap().collect();
        assert!(left.is_empty(), "no partial file: {left:?}");
    }

    #[test]
    fn overflowing_declared_sizes_stop_the_extraction() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let plan = Plan {
            bytes: u64::MAX,
            overflow: true,
            ..Plan::default()
        };
        let r = extract(
            &t.path().join("x.zip"),
            Kind::Zip,
            &plan,
            &dest,
            false,
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert!(matches!(r.outcome, OpOutcome::Failed(_)), "{r:?}");
    }

    #[test]
    fn case_variants_never_overwrite_without_asking() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("c.zip");
        zip_with(
            &p,
            &[Item::File("A.txt", b"upper"), Item::File("a.txt", b"lower")],
        );
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        // is this folder case-blind?
        std::fs::write(dest.join("Probe"), "").unwrap();
        let blind = dest.join("probe").exists();
        std::fs::remove_file(dest.join("Probe")).unwrap();
        let mut ctl = Ctl {
            answer: Some(ConflictAction::Skip),
            ..Ctl::default()
        };
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["A.txt", "a.txt"],
            &dest,
            &mut ctl,
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Done);
        if blind {
            assert_eq!(ctl.asked.len(), 1, "the second name hits the first file");
            assert_eq!(
                std::fs::read_to_string(dest.join("A.txt")).unwrap(),
                "upper"
            );
            assert_eq!(r.skipped, 1);
        } else {
            assert!(ctl.asked.is_empty());
            assert_eq!(
                std::fs::read_to_string(dest.join("a.txt")).unwrap(),
                "lower"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn extracted_files_are_never_group_or_world_writable() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        let mut b = tar::Builder::new(Vec::new());
        for (name, mode) in [("w.txt", 0o777u32), ("x.sh", 0o755), ("r.txt", 0o400)] {
            let mut h = tar::Header::new_gnu();
            h.set_size(1);
            h.set_mode(mode);
            h.set_cksum();
            b.append_data(&mut h, format!("d/{name}"), &b"x"[..])
                .unwrap();
        }
        std::fs::write(&p, b.into_inner().unwrap()).unwrap();
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let r = run(
            &p,
            Kind::Tar,
            &[],
            &["d"],
            &dest,
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Done);
        let mode = |n: &str| {
            std::fs::metadata(dest.join("d").join(n))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        assert_eq!(mode("w.txt") & 0o022, 0, "{:o}", mode("w.txt"));
        assert_eq!(mode("x.sh") & 0o022, 0);
        assert_ne!(mode("x.sh") & 0o100, 0, "still runnable");
        assert_eq!(
            mode("r.txt") & 0o600,
            0o600,
            "the owner can always replace it"
        );
        let dir = std::fs::metadata(dest.join("d"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir & 0o022, 0);
    }

    #[test]
    fn an_entry_never_replaces_the_archive_itself() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.zip");
        zip_with(
            &p,
            &[Item::File("a.zip", b"not a zip"), Item::File("b.txt", b"b")],
        );
        let before = std::fs::read(&p).unwrap();
        let mut ctl = Ctl {
            answer: Some(ConflictAction::Overwrite),
            ..Ctl::default()
        };
        let r = run(
            &p,
            Kind::Zip,
            &[],
            &["a.zip", "b.txt"],
            t.path(),
            &mut ctl,
            &Limits::default(),
        );
        assert_eq!(std::fs::read(&p).unwrap(), before);
        assert!(ctl.asked.is_empty(), "not even asked");
        assert_eq!(r.skipped, 1);
        assert!(t.path().join("b.txt").is_file());
    }

    #[test]
    fn a_zip64_central_directory_with_too_many_entries_is_refused_unread() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("big.zip");
        let mut v = Vec::new();
        // zip64 end of central directory record
        v.extend(0x0606_4b50u32.to_le_bytes());
        v.extend(44u64.to_le_bytes());
        v.extend([45u8, 0, 45, 0]);
        v.extend([0u8; 8]); // disk numbers
        v.extend(50_000_000u64.to_le_bytes()); // entries on this disk
        v.extend(50_000_000u64.to_le_bytes()); // entries total
        v.extend(0u64.to_le_bytes()); // size
        v.extend(0u64.to_le_bytes()); // offset
        // locator
        v.extend(0x0706_4b50u32.to_le_bytes());
        v.extend(0u32.to_le_bytes());
        v.extend(0u64.to_le_bytes()); // where the record is
        v.extend(1u32.to_le_bytes());
        // end of central directory
        v.extend(0x0605_4b50u32.to_le_bytes());
        v.extend([0xffu8; 2]);
        v.extend([0xffu8; 2]);
        v.extend([0xffu8; 2]);
        v.extend([0xffu8; 2]);
        v.extend([0xffu8; 4]);
        v.extend([0xffu8; 4]);
        v.extend([0u8; 2]);
        std::fs::write(&p, v).unwrap();
        let e = read_index(&p, Kind::Zip, false, 1000).unwrap_err();
        assert!(e.contains("50000000"), "{e}");
    }

    // ---- review round 2: tar read in raw mode ----

    /// A tar header block (see `header_block`) followed by `data`.
    fn raw_member(typeflag: u8, size: u64, data: &[u8]) -> Vec<u8> {
        let mut v = header_block(typeflag, size);
        v.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        v.extend(std::iter::repeat_n(0u8, pad));
        v
    }

    fn tgz_file(dir: &Path, parts: &[Vec<u8>]) -> PathBuf {
        let p = dir.join("t.tar.gz");
        let mut e = flate2::write::GzEncoder::new(
            std::fs::File::create(&p).unwrap(),
            flate2::Compression::fast(),
        );
        for part in parts {
            e.write_all(part).unwrap();
        }
        e.write_all(&[0u8; 1024]).unwrap();
        e.finish().unwrap();
        p
    }

    #[test]
    fn a_big_longname_after_a_base256_size_header_is_still_refused() {
        // tar reads this size field as 0; a parser of our own that read all
        // 12 bytes would think a huge file follows and lose its place
        let t = tempfile::tempdir().unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_path("a").unwrap();
        h.set_mode(0o644);
        h.set_size(0);
        h.as_gnu_mut().unwrap().size = [0x80, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        h.set_cksum();
        assert_eq!(h.entry_size().unwrap(), 0);
        let big = vec![b'a'; 1 << 20];
        let p = tgz_file(
            t.path(),
            &[h.as_bytes().to_vec(), raw_member(b'L', 1 << 20, &big)],
        );
        let e = read_index(&p, Kind::TarGz, false, 100).unwrap_err();
        assert!(e.contains("확장 헤더"), "{e}");
    }

    #[test]
    fn a_malformed_pax_record_refuses_the_header() {
        // a bad record must not hide a size or sparse key behind it
        let p = Path::new("a.tar");
        assert!(parse_pax(p, b"zz bogus\n10 size=0\n").is_err());
        assert!(parse_pax(p, b"99 short\n").is_err());
        // trailing NUL padding is fine, and so is a clean record
        assert!(parse_pax(p, b"11 path=ab\n\0\0").is_ok());
        assert_eq!(
            parse_pax(p, b"11 path=ab\n").unwrap().path.as_deref(),
            Some(&b"ab"[..])
        );
    }

    #[test]
    fn a_pax_size_override_is_refused_with_a_message() {
        let t = tempfile::tempdir().unwrap();
        let rec = b"10 size=0\n";
        let p = tgz_file(
            t.path(),
            &[
                raw_member(b'x', rec.len() as u64, rec),
                raw_member(b'0', 0, b""),
            ],
        );
        let e = read_index(&p, Kind::TarGz, false, 100).unwrap_err();
        assert!(e.contains("PAX") && e.contains("size"), "{e}");
    }

    #[test]
    fn a_plain_big_longname_is_refused_too() {
        let t = tempfile::tempdir().unwrap();
        let big = vec![b'a'; 1 << 20];
        let p = tgz_file(t.path(), &[raw_member(b'L', 1 << 20, &big)]);
        assert!(read_index(&p, Kind::TarGz, false, 100).is_err());
    }

    #[test]
    fn gnu_sparse_entries_are_refused_with_a_message() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("s.tar");
        let mut v = raw_member(b'S', 5, b"12345");
        v.extend([0u8; 1024]);
        std::fs::write(&p, v).unwrap();
        let e = read_index(&p, Kind::Tar, false, 100).unwrap_err();
        assert!(e.contains("sparse"), "{e}");
    }

    #[test]
    fn pax_paths_and_gnu_long_names_name_the_next_entry() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("p.tar");
        let rec = {
            let body = b" path=p/ax name.txt\n";
            let n = body.len() + 2;
            format!("{n}{}", String::from_utf8_lossy(body)).into_bytes()
        };
        let mut v = raw_member(b'x', rec.len() as u64, &rec);
        v.extend(raw_member(b'0', 3, b"abc"));
        let long = b"long/dir/name here.txt\0";
        v.extend(raw_member(b'L', long.len() as u64, long));
        v.extend(raw_member(b'0', 1, b"z"));
        v.extend([0u8; 1024]);
        std::fs::write(&p, v).unwrap();
        let idx = read_index(&p, Kind::Tar, false, 100).unwrap();
        assert_eq!(names_at(&idx, &[]), vec!["long", "p"]);
        assert_eq!(
            idx.node(&["p".into(), "ax name.txt".into()][..1], "ax name.txt")
                .unwrap()
                .ordinal,
            Some(0)
        );
        let n = idx
            .node(&["long".into(), "dir".into()], "name here.txt")
            .unwrap();
        assert_eq!(n.ordinal, Some(1), "headers of extensions are not entries");
        // and the ordinals work for extraction and viewing
        let out = t.path().join("o.txt");
        extract_head(&p, Kind::Tar, 1, 10, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"z");
        let dest = t.path().join("out");
        std::fs::create_dir(&dest).unwrap();
        let r = run(
            &p,
            Kind::Tar,
            &[],
            &["p"],
            &dest,
            &mut Ctl::default(),
            &Limits::default(),
        );
        assert_eq!(r.outcome, OpOutcome::Done);
        assert_eq!(std::fs::read(dest.join("p/ax name.txt")).unwrap(), b"abc");
    }

    #[test]
    fn the_file_mode_follows_the_entry_and_the_umask() {
        assert_eq!(final_mode(0o644, 0o022), 0o644);
        assert_eq!(final_mode(0o777, 0o022), 0o755);
        assert_eq!(
            final_mode(0o777, 0o000),
            0o755,
            "never group/other writable"
        );
        assert_eq!(final_mode(0o666, 0o077), 0o600);
        assert_eq!(final_mode(0o755, 0o077), 0o700);
        assert_eq!(final_mode(0o400, 0o022), 0o600, "the owner can replace it");
        assert_eq!(final_mode(0, 0o022), 0o644, "unknown: the usual");
        assert_eq!(final_mode(0, 0o077), 0o600);
    }

    #[test]
    fn head_of_a_link_or_folder_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        tar_with(&p, &[Item::Link("l", "x"), Item::Dir("d/")]);
        let out = t.path().join("o");
        assert!(extract_head(&p, Kind::Tar, 0, 10, &out).is_err());
        assert!(extract_head(&p, Kind::Tar, 1, 10, &out).is_err());
    }

    #[test]
    fn alias202_names_win32_would_misread_never_land_on_their_look_alike() {
        for (kind, name) in KINDS {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join(name);
            make(
                kind,
                &p,
                &[
                    Item::Dir("sub/"),
                    Item::Dir("sub/foo/"),
                    Item::File("sub/foo/x", b"X-foo"),
                    Item::Dir("sub/foo./"),
                    Item::File("sub/foo./x", b"X-foo-dot!"),
                    Item::File("sub/a.txt", b"A"),
                    Item::File("sub/a.txt.", b"A-dot"),
                ],
            );
            let dest = t.path().join("out");
            std::fs::create_dir(&dest).unwrap();
            let idx = read_index(&p, kind, cfg!(windows), 1000).unwrap();
            let plan = plan_extract(&idx, &[], &["sub".to_string()], cfg!(windows));
            let r = extract(
                &p,
                kind,
                &plan,
                &dest,
                false,
                &mut Ctl::default(),
                &Limits::default(),
            );
            assert_eq!(r.outcome, OpOutcome::Done, "{kind:?} {r:?}");
            let read = |rel: &str| std::fs::read_to_string(dest.join(rel)).ok();
            // what Windows can make as it is lands under its own name
            assert_eq!(read("sub/foo/x").as_deref(), Some("X-foo"), "{kind:?}");
            assert_eq!(read("sub/a.txt").as_deref(), Some("A"), "{kind:?}");
            if cfg!(windows) {
                // the rest is not written at all (never onto `foo` or `a.txt`)
                let mut names: Vec<String> = std::fs::read_dir(dest.join("sub"))
                    .unwrap()
                    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                assert_eq!(names, ["a.txt", "foo"], "{kind:?}");
            } else {
                assert_eq!(
                    read("sub/foo./x").as_deref(),
                    Some("X-foo-dot!"),
                    "{kind:?}"
                );
                assert_eq!(read("sub/a.txt.").as_deref(), Some("A-dot"), "{kind:?}");
            }
        }
    }

    /// The names in an archive, in its order.
    fn packed_names(path: &Path, kind: Kind) -> Vec<String> {
        let f = std::fs::File::open(path).unwrap();
        if kind == Kind::Zip {
            let mut z = zip::ZipArchive::new(f).unwrap();
            return (0..z.len())
                .map(|i| z.by_index(i).unwrap().name().unwrap().into_owned())
                .collect();
        }
        let mut t = tar::Archive::new(flate2::read::GzDecoder::new(f));
        (t.entries().unwrap())
            .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    /// On a drive such as exFAT ([`crate::apple_double`], HDIR-386).
    #[test]
    fn a_companion_is_neither_packed_nor_counted_as_skipped() {
        use crate::apple_double::{exfat_look, with_look, write_companion};
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        for f in ["한 글 it's", "mine", "sub/g"] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        std::fs::write(d.join("._mine"), "my own text").unwrap();
        for c in ["._한 글 it's", "._sub", "sub/._g", "._gone"] {
            write_companion(d.join(c));
        }
        std::fs::write(t.path().join("top"), "x").unwrap();
        write_companion(t.path().join("._top"));
        write_companion(t.path().join("._d"));
        // chosen without the file it is beside: meant, so not left out
        let alone = t.path().join("alone.zip");
        let report = with_look(exfat_look, || {
            let cancel = AtomicBool::new(false);
            let chosen = [t.path().join("._top")];
            create_archive(&alone, &chosen, Kind::Zip, false, &cancel, |_, _| {})
        });
        assert_eq!(report.unwrap().unwrap().entries, 1);
        assert_eq!(packed_names(&alone, Kind::Zip), ["._top"]);
        // chosen together, as with "select all"
        let sources = ["._d", "._top", "d", "top"].map(|n| t.path().join(n));
        let out = tempfile::tempdir().unwrap();
        for (file, kind) in [("a.zip", Kind::Zip), ("a.tar.gz", Kind::TarGz)] {
            let dest = out.path().join(file);
            let report = with_look(exfat_look, || {
                let cancel = AtomicBool::new(false);
                create_archive(&dest, &sources, kind, false, &cancel, |_, _| {})
            })
            .unwrap()
            .unwrap();
            assert_eq!((report.entries, report.skipped), (8, 0), "{kind:?}");
            let names: Vec<String> = (packed_names(&dest, kind).iter())
                .map(|n| n.trim_end_matches('/').to_string())
                .collect();
            assert_eq!(
                names,
                [
                    "d",
                    "d/._gone",
                    "d/._mine",
                    "d/mine",
                    "d/sub",
                    "d/sub/g",
                    "d/한 글 it's",
                    "top"
                ],
                "{kind:?}"
            );
        }
    }

    #[test]
    fn create_archive_round_trips_zip_and_tar_gz() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src");
        let nested = src.join("dir").join("inner");
        let empty = src.join("empty");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        let f1 = src.join("one.txt");
        let f2 = nested.join("two.bin");
        std::fs::write(&f1, b"hello zip").unwrap();
        std::fs::write(&f2, b"nested payload").unwrap();

        let out_dir = t.path().join("out");
        std::fs::create_dir(&out_dir).unwrap();
        let cancel = AtomicBool::new(false);

        for (ext, kind) in [("zip", Kind::Zip), ("tar.gz", Kind::TarGz)] {
            let dest = out_dir.join(format!("bundle.{ext}"));
            let report = create_archive(
                &dest,
                &[f1.clone(), src.join("dir"), empty.clone()],
                kind,
                false,
                &cancel,
                |_, _| {},
            )
            .unwrap()
            .expect("not cancelled");
            assert_eq!(
                report.bytes,
                (b"hello zip".len() + b"nested payload".len()) as u64
            );
            assert!(report.entries >= 3);
            assert_eq!(report.skipped, 0);

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o644, "{kind:?} mode should be 0644");
            }

            // Re-open with read_index and verify entries exist
            let idx = read_index(&dest, kind, false, MAX_ENTRIES).unwrap();
            let top = list_entries(&idx, &[], false).unwrap();
            let names: Vec<_> = top.iter().map(|e| e.name.as_str()).collect();
            assert!(names.contains(&"one.txt"), "{kind:?}: {names:?}");
            assert!(names.contains(&"dir"), "{kind:?}: {names:?}");
            assert!(names.contains(&"empty"), "{kind:?}: {names:?}");

            // overwrite = false refuses existing file
            assert!(
                create_archive(
                    &dest,
                    std::slice::from_ref(&f1),
                    kind,
                    false,
                    &cancel,
                    |_, _| {}
                )
                .is_err()
            );
            assert!(
                create_archive(
                    &dest,
                    std::slice::from_ref(&f1),
                    kind,
                    true,
                    &cancel,
                    |_, _| {}
                )
                .unwrap()
                .is_some()
            );
        }

        // Non-ASCII (Korean) filename round-trip
        let ko = src.join("한글 파일.txt");
        std::fs::write(&ko, b"ko").unwrap();
        for (ext, kind) in [("zip", Kind::Zip), ("tar.gz", Kind::TarGz)] {
            let dest = out_dir.join(format!("ko.{ext}"));
            create_archive(
                &dest,
                std::slice::from_ref(&ko),
                kind,
                false,
                &cancel,
                |_, _| {},
            )
            .unwrap()
            .unwrap();
            let idx = read_index(&dest, kind, false, MAX_ENTRIES).unwrap();
            let top = list_entries(&idx, &[], false).unwrap();
            assert!(top.iter().any(|e| e.name == "한글 파일.txt"), "{kind:?}");
        }

        // Symlink-only source fails instead of producing an empty archive
        #[cfg(unix)]
        {
            let link = src.join("sym");
            std::os::unix::fs::symlink(&f1, &link).unwrap();
            let sdest = out_dir.join("sym-only.zip");
            assert!(
                create_archive(
                    &sdest,
                    std::slice::from_ref(&link),
                    Kind::Zip,
                    false,
                    &cancel,
                    |_, _| {}
                )
                .is_err()
            );
            assert!(!sdest.exists());
            let r = create_archive(
                &out_dir.join("mixed.zip"),
                &[f1.clone(), link],
                Kind::Zip,
                false,
                &cancel,
                |_, _| {},
            )
            .unwrap()
            .unwrap();
            assert_eq!(r.skipped, 1);
            assert_eq!(r.entries, 1);
        }

        // Creating inside a source folder is refused
        assert!(
            create_archive(
                &nested.join("self.zip"),
                std::slice::from_ref(&src),
                Kind::Zip,
                false,
                &cancel,
                |_, _| {}
            )
            .is_err()
        );

        // Cancellation leaves no destination file behind
        let cancelled = AtomicBool::new(true);
        let cdest = out_dir.join("cancelled.zip");
        assert_eq!(
            create_archive(&cdest, &[f1], Kind::Zip, false, &cancelled, |_, _| {}),
            Ok(None)
        );
        assert!(!cdest.exists());
    }
}

#[cfg(test)]
#[path = "archive_io_flush_tests.rs"]
mod flush_tests;

#[cfg(test)]
mod egg_tests;
#[cfg(test)]
mod pack_tests;
#[cfg(test)]
mod sevenz_tests;
