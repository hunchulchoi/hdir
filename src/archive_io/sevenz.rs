//! `.7z` (HDIR-463): the list, single entries into the [`Extractor`], and
//! making one. The library only decodes and encodes: it never writes a file
//! of an entry.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;

use sevenz_rust2::{
    Archive, ArchiveEntry, ArchiveWriter, BlockDecoder, Error, NtTime, Password, SourceReader,
};

use super::*;

/// Most bytes the start of a 7z may say its list takes.
const MAX_HEADER: u64 = 64 << 20;
const MAX_QUICK_HEADER: u64 = 16 << 20;
/// Most memory reading the list may take.
const HEADER_MEMORY: u64 = 256 << 20;
const QUICK_MEMORY: u64 = 64 << 20;
/// No solid block of a made archive holds more than this (but for one file
/// that is bigger), so that opening one file later stays quick.
const BLOCK_BYTES: u64 = 64 << 20;

pub(super) fn hidden_list_msg() -> String {
    crate::i18n::t(
        "목록까지 암호화된 7z는 지원하지 않음",
        "This 7z hides its list behind a password: not supported",
    )
    .to_string()
}

/// What the library says, in our words.
fn says(path: &Path, e: Error) -> String {
    match e {
        Error::MaxMemLimited { .. } => read_err(path, memory_msg()),
        Error::PasswordRequired => hidden_list_msg(),
        // (built without decryption: its method is not known)
        Error::UnsupportedCompressionMethod(m) if m.starts_with("AES") => hidden_list_msg(),
        Error::UnsupportedCompressionMethod(m) => read_err(
            path,
            crate::tr!(
                "지원하지 않는 압축 방식: {}",
                "Unsupported compression method: {}",
                m
            ),
        ),
        e => read_err(path, e),
    }
}

fn kib(bytes: u64) -> usize {
    usize::try_from(bytes / 1024).unwrap_or(usize::MAX)
}

/// A reader that fails once `stop` says so.
struct Stoppable<'a> {
    inner: File,
    stop: &'a dyn Fn() -> bool,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other(cancelled_msg()));
        }
        self.inner.read(buf)
    }
}

impl Seek for Stoppable<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// The file at `path` and its parsed list.
fn open(path: &Path, quick: Option<Quick>) -> Result<(File, Archive), String> {
    let mut file = open_regular(path)?;
    let (header, memory) = match quick {
        Some(_) => (MAX_QUICK_HEADER, QUICK_MEMORY),
        None => (MAX_HEADER, HEADER_MEMORY),
    };
    let mut start = [0u8; 32];
    file.read_exact(&mut start)
        .and_then(|()| file.rewind())
        .map_err(|e| read_err(path, e))?;
    if u64::from_le_bytes(start[20..28].try_into().unwrap_or([0xff; 8])) > header {
        return Err(read_err(
            path,
            crate::i18n::t("목록이 너무 큼", "Its list is too big"),
        ));
    }
    let memory = kib(memory.min(memory_limit()));
    let none = || false;
    let mut source = Stoppable {
        inner: file,
        stop: quick.map_or(&none, |q| q.stop),
    };
    let archive = Archive::read_with_memory_limit(&mut source, &Password::empty(), memory)
        .map_err(|e| says(path, e))?;
    let cap = quick.map_or(MAX_ENTRIES, |q| q.cap);
    if archive.files.len() > cap {
        return Err(read_err(
            path,
            crate::i18n::t("항목이 너무 많음", "Too many entries"),
        ));
    }
    Ok((source.inner, archive))
}

/// The Unix mode 7-Zip keeps in the high half of the attributes.
fn unix_mode(e: &ArchiveEntry) -> u32 {
    let a = e.windows_attributes;
    if e.has_windows_attributes && a & 0x8000 != 0 {
        a >> 16
    } else {
        0
    }
}

fn kind_of_entry(e: &ArchiveEntry) -> NodeKind {
    if e.is_directory {
        NodeKind::Dir
    } else if unix_mode(e) & 0o170_000 == 0o120_000 {
        NodeKind::Link
    } else {
        NodeKind::File
    }
}

/// A Windows file time (100 ns since 1601) as a time of this machine.
fn time_of(t: NtTime) -> Option<SystemTime> {
    let ticks = u64::from(t);
    let since = Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100);
    let epoch = Duration::from_secs(11_644_473_600);
    UNIX_EPOCH.checked_add(since.checked_sub(epoch)?)
}

pub(super) fn index(path: &Path, idx: &mut Index, quick: Option<Quick>) -> Result<(), String> {
    let (_, archive) = open(path, quick)?;
    // a packed size is only known of a file that has a block to itself
    let map = &archive.stream_map;
    let mut files_in = vec![0usize; archive.blocks.len()];
    for (e, block) in archive.files.iter().zip(&map.file_block_index) {
        if let (true, Some(b)) = (e.has_stream, block) {
            *files_in.get_mut(*b).ok_or_else(|| panicked(path))? += 1;
        }
    }
    let packed_of = |b: usize| -> Option<u64> {
        let first = map.block_first_pack_stream_index();
        let end = first.get(b + 1).copied();
        let sizes = archive.pack_sizes();
        sizes
            .get(*first.get(b)?..end.unwrap_or(sizes.len()))
            .map(|s| s.iter().fold(0u64, |a, n| a.saturating_add(*n)))
    };
    for (i, e) in archive.files.iter().enumerate() {
        // a mark that a file is to be deleted, not an entry
        if e.is_anti_item {
            continue;
        }
        let kind = kind_of_entry(e);
        let block = map.file_block_index.get(i).ok_or_else(|| panicked(path))?;
        let block = block.filter(|_| e.has_stream);
        let packed = match block.filter(|b| files_in.get(*b) == Some(&1)) {
            Some(b) => packed_of(b).ok_or_else(|| panicked(path))?,
            None => 0,
        };
        let raw = RawEntry {
            name: e.name.clone(),
            kind,
            size: if kind == NodeKind::File { e.size } else { 0 },
            packed,
            mtime: e
                .has_last_modified_date
                .then(|| time_of(e.last_modified_date))
                .flatten(),
            mode: unix_mode(e) & 0o7777,
            encrypted: e.has_stream && archive.is_file_encrypted(i),
        };
        if !idx.add(i, &raw) {
            break;
        }
    }
    Ok(())
}

/// Read to the end what nobody wants, hearing a stop.
fn drain(r: &mut dyn Read, stop: &dyn Fn() -> bool) -> io::Result<bool> {
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if stop() {
            return Ok(false);
        }
        if r.read(&mut buf)? == 0 {
            return Ok(true);
        }
    }
}

pub(super) fn head(
    path: &Path,
    ordinal: usize,
    cancel: &AtomicBool,
    write: &dyn Fn(&mut dyn Read) -> Result<(), String>,
) -> Result<(), String> {
    let stop = || cancel.load(Ordering::Relaxed);
    if stop() {
        return Err(cancelled_msg());
    }
    let (mut file, archive) = open(path, None)?;
    let entry = archive.files.get(ordinal).ok_or_else(no_entry_msg)?;
    if kind_of_entry(entry) != NodeKind::File {
        return Err(not_a_file_msg());
    }
    let block = archive.stream_map.file_block_index.get(ordinal);
    let block = block.ok_or_else(|| panicked(path))?;
    let Some(block) = block.filter(|_| entry.has_stream) else {
        return write(&mut io::empty());
    };
    if archive.is_file_encrypted(ordinal) {
        return Err(encrypted_msg());
    }
    let first = archive.stream_map.block_first_file_index.get(block);
    let mut next = *first.ok_or_else(|| panicked(path))?;
    let mut found = None;
    let password = Password::empty();
    let memory = kib(memory_limit());
    BlockDecoder::new_with_memory_limit(1, memory, block, &archive, &password, &mut file)
        .for_each_entries(&mut |_, r| {
            let this = next;
            next += 1;
            if this < ordinal {
                if !drain(r, &stop)? {
                    found = Some(Err(cancelled_msg()));
                    return Ok(false);
                }
                return Ok(true);
            }
            found = Some(write(r));
            Ok(false)
        })
        .map_err(|e| says(path, e))?;
    found.unwrap_or_else(|| Err(no_entry_msg()))
}

impl Extractor<'_> {
    pub(super) fn sevenz(&mut self, path: &Path, plan: &Plan) -> Result<(), Stop> {
        let (file, archive) = open(path, None)?;
        let packed = Arc::new(AtomicU64::new(0));
        let mut source = Counting {
            inner: file,
            n: Arc::clone(&packed),
        };
        let basis = Basis::Stream(packed);
        // by block: each is gone through once
        let mut wanted: BTreeMap<usize, HashMap<usize, &PlanItem>> = BTreeMap::new();
        for item in &plan.items {
            if self.ctl.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            match item.kind {
                NodeKind::Dir => self.make_dir(item)?,
                NodeKind::Link => self.skip_link(item),
                NodeKind::File if item.encrypted => self.skip_encrypted(item),
                NodeKind::File => {
                    let Some((o, entry)) =
                        item.ordinal.and_then(|o| Some((o, archive.files.get(o)?)))
                    else {
                        self.skip_missing(item);
                        continue;
                    };
                    let Some(block) = archive.stream_map.file_block_index.get(o) else {
                        return Err(Stop::Fatal(panicked(path)));
                    };
                    match block.filter(|_| entry.has_stream) {
                        Some(b) => {
                            wanted.entry(b).or_default().insert(o, item);
                        }
                        None => self.write_file(item, &mut io::empty(), &basis)?,
                    }
                }
            }
        }
        let password = Password::empty();
        let memory = kib(memory_limit());
        for (block, mut items) in wanted {
            let Some(&first) = archive.stream_map.block_first_file_index.get(block) else {
                return Err(Stop::Fatal(panicked(path)));
            };
            let mut next = first;
            let (mut started, mut stopped) = (false, None);
            let done = BlockDecoder::new_with_memory_limit(
                1,
                memory,
                block,
                &archive,
                &password,
                &mut source,
            )
            .for_each_entries(&mut |_, r| {
                started = true;
                let this = next;
                next += 1;
                if let Some(item) = items.remove(&this) {
                    if let Err(stop) = self.write_file(item, r, &basis) {
                        stopped = Some(stop);
                        return Ok(false);
                    }
                    if items.is_empty() {
                        return Ok(false);
                    }
                }
                if !drain(r, &|| self.ctl.is_cancelled())? {
                    stopped = Some(Stop::Cancelled);
                    return Ok(false);
                }
                Ok(true)
            });
            if let Some(stop) = stopped {
                return Err(stop);
            }
            let mut left: Vec<&PlanItem> = items.into_values().collect();
            left.sort_by(|a, b| a.rel.cmp(&b.rel));
            match done {
                Ok(_) => left.into_iter().for_each(|item| self.skip_missing(item)),
                // it cannot be decoded at all: each of its files says why
                Err(e) if !started => {
                    let why = says(path, e);
                    for item in left {
                        self.skip(&item.rel, format!("{}: {why}", item.rel.display()));
                    }
                }
                Err(e) => return Err(Stop::Fatal(says(path, e))),
            }
        }
        Ok(())
    }
}

/// Which files (by their sizes) go into one solid block each.
pub(super) fn blocks(sizes: &[u64], limit: u64) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut from, mut sum) = (0, 0u64);
    for (i, size) in sizes.iter().enumerate() {
        if i > from && sum.saturating_add(*size) > limit {
            out.push(from..i);
            (from, sum) = (i, 0);
        }
        sum = sum.saturating_add(*size);
    }
    if from < sizes.len() {
        out.push(from..sizes.len());
    }
    out
}

struct Progress<'a> {
    written: u64,
    on: &'a mut dyn FnMut(&str, u64),
    /// A source changed: said in our words, not as the library wraps it.
    changed: Option<String>,
}

impl Progress<'_> {
    fn changed(&mut self, name: &str) -> io::Error {
        let why = crate::tr!(
            "압축 중 파일 크기가 바뀜: {}",
            "File changed size while it was read: {}",
            name
        );
        self.changed = Some(why.clone());
        io::Error::other(why)
    }
}

/// A file being packed, opened only when its turn comes.
struct Source<'a, 'p> {
    item: &'a PackItem,
    left: u64,
    file: Option<File>,
    cancel: &'a AtomicBool,
    progress: &'a RefCell<Progress<'p>>,
}

impl Read for Source<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other(cancelled_msg()));
        }
        let name = &self.item.name;
        let changed = || self.progress.borrow_mut().changed(name);
        if self.left == 0 {
            // one more byte: there must be none
            if let Some(mut f) = self.file.take()
                && f.read(&mut [0])? != 0
            {
                return Err(changed());
            }
            return Ok(0);
        }
        let file = match &mut self.file {
            Some(f) => f,
            none => {
                let f = crate::platform::open_source(&self.item.path)?.ok_or_else(changed)?;
                if f.metadata()?.len() != self.left {
                    return Err(changed());
                }
                none.insert(f)
            }
        };
        let most = usize::try_from(self.left).map_or(buf.len(), |n| n.min(buf.len()));
        let n = file.read(&mut buf[..most])?;
        if n == 0 && most > 0 {
            return Err(changed());
        }
        self.left -= n as u64;
        let mut p = self.progress.borrow_mut();
        p.written += n as u64;
        let written = p.written;
        (p.on)(&self.item.name, written);
        Ok(n)
    }
}

/// Name, time and mode as 7-Zip keeps them.
fn entry_of(mut e: ArchiveEntry, meta: &fs::Metadata) -> ArchiveEntry {
    let mut attributes = if meta.is_dir() { 0x10 } else { 0x20 };
    if meta.permissions().readonly() {
        attributes |= 0x1;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        attributes |= 0x8000 | ((meta.mode() & 0xffff) << 16);
    }
    e.has_windows_attributes = true;
    e.windows_attributes = attributes;
    if let Some(t) = meta.modified().ok().and_then(|t| NtTime::try_from(t).ok()) {
        e.has_last_modified_date = true;
        e.last_modified_date = t;
    }
    e
}

/// Write `items` into `out` as a 7z (LZMA2): how many entries, or `None`
/// when cancelled.
pub(super) fn create(
    items: &[PackItem],
    out: &mut File,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&str, u64),
    skipped: &mut usize,
) -> Result<Option<usize>, String> {
    let failed = |e: &dyn std::fmt::Display| e.to_string();
    let mut writer = ArchiveWriter::new(out).map_err(|e| failed(&e))?;
    let mut entries = 0;
    let progress = RefCell::new(Progress {
        written: 0,
        on: on_progress,
        changed: None,
    });
    let (mut files, mut empties) = (Vec::new(), Vec::new());
    for item in items {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if item.is_dir {
            let meta = fs::symlink_metadata(&item.path).map_err(|e| failed(&e))?;
            if !meta.is_dir() {
                *skipped += 1;
                continue;
            }
            let entry = entry_of(ArchiveEntry::new_directory(&item.name), &meta);
            writer
                .push_archive_entry::<&[u8]>(entry, None)
                .map_err(|e| failed(&e))?;
            entries += 1;
            continue;
        }
        // (closed again at once: it is opened when its turn comes)
        let meta = crate::platform::open_source(&item.path)
            .and_then(|f| f.map(|f| f.metadata()).transpose())
            .map_err(|e| failed(&e))?;
        let Some(meta) = meta.filter(|m| m.is_file()) else {
            *skipped += 1;
            continue;
        };
        entries += 1;
        if meta.len() == 0 {
            empties.push(item);
            let mut p = progress.borrow_mut();
            let written = p.written;
            (p.on)(&item.name, written);
        } else {
            let entry = entry_of(ArchiveEntry::new_file(&item.name), &meta);
            files.push((item, meta.len(), entry));
        }
    }
    let sizes: Vec<u64> = files.iter().map(|f| f.1).collect();
    let mut files = files.into_iter();
    for block in blocks(&sizes, BLOCK_BYTES) {
        let (mut listed, mut readers) = (Vec::new(), Vec::new());
        for (item, size, entry) in files.by_ref().take(block.len()) {
            listed.push(entry);
            readers.push(SourceReader::new(Source {
                item,
                left: size,
                file: None,
                cancel,
                progress: &progress,
            }));
        }
        let pushed = writer.push_archive_entries(listed, readers).map(|_| ());
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        pushed.map_err(|e| {
            let changed = progress.borrow_mut().changed.take();
            changed.unwrap_or_else(|| failed(&e))
        })?;
    }
    // after the others: one that got data meanwhile is found
    for item in empties {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let changed = || progress.borrow_mut().changed(&item.name).to_string();
        let mut file = crate::platform::open_source(&item.path)
            .map_err(|e| failed(&e))?
            .ok_or_else(changed)?;
        let meta = file.metadata().map_err(|e| failed(&e))?;
        if !meta.is_file() || file.read(&mut [0]).map_err(|e| failed(&e))? != 0 {
            return Err(changed());
        }
        let entry = entry_of(ArchiveEntry::new_file(&item.name), &meta);
        writer
            .push_archive_entry::<&[u8]>(entry, None)
            .map_err(|e| failed(&e))?;
    }
    writer.finish().map_err(|e| failed(&e))?;
    Ok(Some(entries))
}
