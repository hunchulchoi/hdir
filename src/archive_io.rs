//! Archive browsing (HDIR-152), the IO layer: reads the entry list of a zip /
//! tar / tar.gz on a worker, extracts entries safely, and plugs the archive
//! into a panel as a read-only [`Vfs`]. The decisions (paths, tree, plan)
//! are in [`crate::archive`].

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::archive::{
    Index, Kind, MAX_ENTRIES, NodeKind, Plan, PlanItem, RawEntry, inner_of, list_entries,
};
use crate::fs_ops::{ConflictAction, OpControl, OpOutcome, OpReport};
use crate::loader::Listing;
use crate::vfs::Vfs;

/// An opened archive file: its entry list is read once (on the first
/// listing, on a loader worker) and kept until the file changes.
#[derive(Debug)]
pub struct ArchiveSession {
    pub path: PathBuf,
    pub kind: Kind,
    cache: Mutex<Option<Cached>>,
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
        }
    }

    /// The entry list, read now when it is not cached (blocks: call it off
    /// the UI thread).
    pub fn index(&self) -> Result<Arc<Index>, String> {
        let stamp = fs::metadata(&self.path)
            .ok()
            .map(|m| (m.len(), m.modified().ok()));
        let mut cache = self.cache.lock().map_err(|_| poisoned())?;
        if let Some(c) = cache.as_ref()
            && stamp.is_some()
            && c.stamp == stamp
        {
            return Ok(Arc::clone(&c.index));
        }
        let index = Arc::new(read_index(
            &self.path,
            self.kind,
            cfg!(windows),
            MAX_ENTRIES,
        )?);
        *cache = Some(Cached {
            stamp,
            index: Arc::clone(&index),
        });
        Ok(index)
    }

    /// The entry list when it is already read; never waits.
    pub fn cached(&self) -> Option<Arc<Index>> {
        let cache = self.cache.try_lock().ok()?;
        cache.as_ref().map(|c| Arc::clone(&c.index))
    }

    /// A note about the cached list: entries left out, list cut short.
    /// Never waits for a read in progress.
    pub fn notice(&self) -> Option<String> {
        let cache = self.cache.try_lock().ok()?;
        let index = &cache.as_ref()?.index;
        let mut notes = Vec::new();
        if index.unsafe_skipped > 0 {
            notes.push(crate::tr!(
                "안전하지 않은 경로의 항목 {}개는 표시하지 않음",
                "{} entries with unsafe paths are not shown",
                index.unsafe_skipped
            ));
        }
        if index.truncated {
            notes.push(crate::tr!(
                "항목이 너무 많아 {}개까지만 표시함",
                "Too many entries: only the first {} are shown",
                MAX_ENTRIES
            ));
        }
        (!notes.is_empty()).then(|| notes.join(" · "))
    }
}

fn poisoned() -> String {
    crate::i18n::t("내부 오류", "Internal error").to_string()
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
            Some(rows) => Ok((rows, 0)),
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
        .map(|s| UNIX_EPOCH + Duration::from_secs(s))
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

fn tar_index(path: &Path, r: impl Read, idx: &mut Index) -> Result<(), String> {
    let mut archive = tar::Archive::new(r);
    let entries = archive.entries().map_err(|e| read_err(path, e))?;
    for (i, e) in entries.enumerate() {
        let e = e.map_err(|e| read_err(path, e))?;
        let Some(kind) = tar_kind(e.header().entry_type()) else {
            continue;
        };
        let raw = RawEntry {
            name: String::from_utf8_lossy(&e.path_bytes()).into_owned(),
            kind,
            size: if kind == NodeKind::File { e.size() } else { 0 },
            packed: 0,
            mtime: e
                .header()
                .mtime()
                .ok()
                .map(|s| UNIX_EPOCH + Duration::from_secs(s)),
            mode: e.header().mode().unwrap_or(0) & 0o7777,
            encrypted: false,
        };
        if !idx.add(i, &raw) {
            break;
        }
    }
    Ok(())
}

/// Read the entry list of the archive at `path`.
pub fn read_index(path: &Path, kind: Kind, windows: bool, cap: usize) -> Result<Index, String> {
    let file = File::open(path).map_err(|e| read_err(path, e))?;
    let mut idx = Index::with_cap(windows, cap);
    match kind {
        Kind::Zip => {
            let z = zip::ZipArchive::new(BufReader::new(file)).map_err(|e| read_err(path, e))?;
            for i in 0..z.len() {
                let e = z.by_index_data(i).map_err(|e| read_err(path, e))?;
                if !idx.add(i, &zip_raw(&e)) {
                    break;
                }
            }
        }
        Kind::Tar => tar_index(path, BufReader::new(file), &mut idx)?,
        Kind::TarGz => tar_index(
            path,
            flate2::read::GzDecoder::new(BufReader::new(file)),
            &mut idx,
        )?,
    }
    Ok(idx)
}

/// What an extraction may not do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Free bytes at the destination (None: unknown, not checked).
    pub free_bytes: Option<u64>,
    pub max_ratio: u64,
    pub ratio_floor: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            free_bytes: None,
            max_ratio: crate::archive::MAX_RATIO,
            ratio_floor: crate::archive::RATIO_FLOOR,
        }
    }
}

impl Limits {
    fn ratio_ok(&self, packed: u64, written: u64) -> bool {
        written <= self.ratio_floor || written <= packed.max(1).saturating_mul(self.max_ratio)
    }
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

struct Extractor<'a> {
    dest: &'a Path,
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
}

impl<'a> Extractor<'a> {
    fn new(dest: &'a Path, ctl: &'a mut dyn OpControl, limits: &'a Limits, plan: &Plan) -> Self {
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
            ctl,
            limits,
            made: HashSet::new(),
            tops,
            overwritten: 0,
            skipped: 0,
            warnings: Vec::new(),
            total: 0,
            parts: 0,
        }
    }

    /// One entry is left out: counted, said, and its top-level item marked.
    fn skip(&mut self, rel: &Path, why: String) {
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
                    fs::create_dir(&cur).map_err(|e| format!("{}: {e}", cur.display()))?;
                }
                Err(e) => return Err(format!("{}: {e}", cur.display())),
            }
            self.made.insert(cur.clone());
        }
        Ok(())
    }

    fn make_dir(&mut self, item: &PlanItem) {
        if let Err(e) = self.ensure_dir(&item.rel) {
            self.skip(&item.rel, e);
        }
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
        let target = self.dest.join(&item.rel);
        let parent = item.rel.parent().unwrap_or(Path::new(""));
        if let Err(e) = self.ensure_dir(parent) {
            self.skip(&item.rel, e);
            return Ok(());
        }
        let mut replaces = false;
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
                return Ok(());
            }
            Ok(_) => match self.ctl.on_conflict(&target) {
                ConflictAction::Overwrite => replaces = true,
                ConflictAction::Skip => {
                    self.skipped += 1;
                    self.mark_bad(&item.rel);
                    return Ok(());
                }
                ConflictAction::Cancel => return Err(Stop::Cancelled),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                self.skip(&item.rel, format!("{}: {e}", target.display()));
                return Ok(());
            }
        }
        self.parts += 1;
        let dir = target.parent().unwrap_or(self.dest);
        let part = dir.join(format!(".hdir-part-{}-{}", std::process::id(), self.parts));
        let mut out = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
        {
            Ok(f) => f,
            Err(e) => {
                self.skip(&item.rel, format!("{}: {e}", target.display()));
                return Ok(());
            }
        };
        let r = self.copy(item, reader, basis, &mut out, &target);
        if let Err(e) = r {
            drop(out);
            let _ = fs::remove_file(&part);
            return Err(e);
        }
        if let Some(t) = item.mtime {
            let _ = out.set_modified(t);
        }
        #[cfg(unix)]
        if item.mode != 0 {
            use std::os::unix::fs::PermissionsExt;
            let _ = out.set_permissions(fs::Permissions::from_mode((item.mode & 0o777) | 0o600));
        }
        drop(out);
        if replaces {
            let _ = fs::remove_file(&target);
        }
        if let Err(e) = fs::rename(&part, &target) {
            let _ = fs::remove_file(&part);
            self.skip(&item.rel, format!("{}: {e}", target.display()));
            return Ok(());
        }
        if replaces {
            self.overwritten += 1;
        }
        self.ctl.on_file_done(&target);
        Ok(())
    }

    fn mark_bad(&mut self, rel: &Path) {
        if let Some(first) = rel.components().next()
            && let Some(t) = self.tops.iter_mut().find(|(n, _)| n == first.as_os_str())
        {
            t.1 = false;
        }
    }

    fn copy(
        &mut self,
        item: &PlanItem,
        reader: &mut dyn Read,
        basis: &Basis,
        out: &mut File,
        target: &Path,
    ) -> Result<(), Stop> {
        let mut buf = vec![0u8; 64 * 1024];
        let mut written = 0u64;
        loop {
            if self.ctl.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            let n = reader
                .read(&mut buf)
                .map_err(|e| Stop::Fatal(read_err(target, e)))?;
            if n == 0 {
                return Ok(());
            }
            written += n as u64;
            self.total += n as u64;
            // sizes in a header are only claims: more than it says, or more
            // than the packed size makes believable, stops it
            if written > item.size {
                return Err(Stop::Fatal(crate::tr!(
                    "항목이 선언된 크기보다 커서 중단함: {}",
                    "Stopped, the entry is bigger than it says: {}",
                    item.rel.display()
                )));
            }
            let ok = match basis {
                Basis::Entry(p) => self.limits.ratio_ok(*p, written),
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
            out.write_all(&buf[..n])
                .map_err(|e| Stop::Fatal(format!("{}: {e}", target.display())))?;
            self.ctl.on_progress(n as u64, target);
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
                NodeKind::Dir => self.make_dir(item),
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
                NodeKind::Dir => self.make_dir(item),
                NodeKind::Link => self.skip_link(item),
                NodeKind::File => {
                    if let Some(o) = item.ordinal {
                        wanted.insert(o, item);
                    }
                }
            }
        }
        let file = File::open(path).map_err(|e| Stop::Fatal(read_err(path, e)))?;
        let packed = Arc::new(AtomicU64::new(0));
        let counted = Counting {
            inner: file,
            n: Arc::clone(&packed),
        };
        if gz {
            let r = flate2::read::GzDecoder::new(BufReader::new(counted));
            self.tar_stream(path, r, wanted, &Basis::Stream(packed))
        } else {
            self.tar_stream(path, BufReader::new(counted), wanted, &Basis::None)
        }
    }

    fn tar_stream(
        &mut self,
        path: &Path,
        r: impl Read,
        mut wanted: HashMap<usize, &PlanItem>,
        basis: &Basis,
    ) -> Result<(), Stop> {
        let mut archive = tar::Archive::new(r);
        let entries = archive
            .entries()
            .map_err(|e| Stop::Fatal(read_err(path, e)))?;
        for (i, e) in entries.enumerate() {
            if wanted.is_empty() {
                break;
            }
            if self.ctl.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            let mut e = e.map_err(|e| Stop::Fatal(read_err(path, e)))?;
            if let Some(item) = wanted.remove(&i) {
                self.write_file(item, &mut e, basis)?;
            }
        }
        for item in wanted.into_values() {
            self.skip(
                &item.rel,
                crate::tr!(
                    "압축 파일에서 찾지 못함: {}",
                    "Not found in the archive: {}",
                    item.rel.display()
                ),
            );
        }
        Ok(())
    }
}

/// Write what `plan` says under `dest`.
pub fn extract(
    path: &Path,
    kind: Kind,
    plan: &Plan,
    dest: &Path,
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
    if let Some(free) = limits.free_bytes
        && plan.bytes > free
    {
        return OpReport::failed(crate::tr!(
            "공간이 부족함 (필요 {}바이트, 남음 {}바이트)",
            "Not enough space ({} bytes needed, {} free)",
            plan.bytes,
            free
        ));
    }
    let mut x = Extractor::new(dest, ctl, limits, plan);
    for why in &plan.refused {
        x.skipped += 1;
        x.warnings.push(why.clone());
    }
    let result = match kind {
        Kind::Zip => x.zip(path, plan),
        Kind::Tar => x.tar(path, plan, false),
        Kind::TarGz => x.tar(path, plan, true),
    };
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
    report
}

/// Write the first `max_bytes` of entry number `ordinal` to the file `out`.
pub fn extract_head(
    path: &Path,
    kind: Kind,
    ordinal: usize,
    max_bytes: u64,
    out: &Path,
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| read_err(path, e))?;
    let not_a_file = || {
        crate::i18n::t(
            "폴더나 링크는 열 수 없음",
            "Folders and links cannot be opened",
        )
        .to_string()
    };
    let write = |r: &mut dyn Read| -> Result<(), String> {
        let mut f = File::create(out).map_err(|e| format!("{}: {e}", out.display()))?;
        io::copy(&mut r.take(max_bytes), &mut f).map_err(|e| read_err(path, e))?;
        Ok(())
    };
    match kind {
        Kind::Zip => {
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
        Kind::Tar => tar_head(path, BufReader::new(file), ordinal, &write, &not_a_file),
        Kind::TarGz => tar_head(
            path,
            flate2::read::GzDecoder::new(BufReader::new(file)),
            ordinal,
            &write,
            &not_a_file,
        ),
    }
}

fn tar_head(
    path: &Path,
    r: impl Read,
    ordinal: usize,
    write: &dyn Fn(&mut dyn Read) -> Result<(), String>,
    not_a_file: &dyn Fn() -> String,
) -> Result<(), String> {
    let mut archive = tar::Archive::new(r);
    let entries = archive.entries().map_err(|e| read_err(path, e))?;
    for (i, e) in entries.enumerate() {
        let mut e = e.map_err(|e| read_err(path, e))?;
        if i == ordinal {
            if tar_kind(e.header().entry_type()) != Some(NodeKind::File) {
                return Err(not_a_file());
            }
            return write(&mut e);
        }
    }
    Err(crate::i18n::t("압축 파일에 없는 항목", "No such entry in the archive").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{NodeKind, plan_extract};
    use crate::fs_ops::{ConflictAction, OpOutcome};
    use std::io::Write;

    /// What a test archive holds.
    enum Item<'a> {
        File(&'a str, &'a [u8]),
        Dir(&'a str),
        Link(&'a str, &'a str),
    }

    fn zip_with(path: &Path, items: &[Item]) {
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

    fn tar_with(path: &Path, items: &[Item]) {
        std::fs::write(path, tar_bytes(items)).unwrap();
    }

    fn tgz_with(path: &Path, items: &[Item]) {
        let f = std::fs::File::create(path).unwrap();
        let mut e = flate2::write::GzEncoder::new(f, flate2::Compression::default());
        e.write_all(&tar_bytes(items)).unwrap();
        e.finish().unwrap();
    }

    fn make(kind: Kind, path: &Path, items: &[Item]) {
        match kind {
            Kind::Zip => zip_with(path, items),
            Kind::Tar => tar_with(path, items),
            Kind::TarGz => tgz_with(path, items),
        }
    }

    const KINDS: [(Kind, &str); 3] = [
        (Kind::Zip, "a.zip"),
        (Kind::Tar, "a.tar"),
        (Kind::TarGz, "a.tar.gz"),
    ];

    #[derive(Default)]
    struct Ctl {
        answer: Option<ConflictAction>,
        asked: Vec<PathBuf>,
        cancel: bool,
        bytes: u64,
        files: Vec<PathBuf>,
    }

    impl OpControl for Ctl {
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
        extract(arc, kind, &plan, dest, ctl, limits)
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
        let (root, skipped) = vfs.list(&p, true).unwrap();
        assert_eq!(skipped, 0);
        let names: Vec<_> = root.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["..", "docs", "top 파일.txt"]);
        let (sub, _) = vfs.list(&p.join("docs").join("sub"), true).unwrap();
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

    #[test]
    fn head_of_a_link_or_folder_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.tar");
        tar_with(&p, &[Item::Link("l", "x"), Item::Dir("d/")]);
        let out = t.path().join("o");
        assert!(extract_head(&p, Kind::Tar, 0, 10, &out).is_err());
        assert!(extract_head(&p, Kind::Tar, 1, 10, &out).is_err());
    }
}
