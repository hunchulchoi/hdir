//! `.egg` (HDIR-463): the list and single entries into the [`Extractor`].
//! A split set is put together here: only the files beside the first volume
//! that have its name with the next numbers are opened.

use unegg::{CompressionMethod, EggArchive, EggError, EggFileEntry};

use super::*;
use crate::archive::{volume_name, volume_of};

const SIGN: &[u8] = b"EGGA";
const SPLIT: u32 = 0x24F5_A262;
const END: u32 = 0x08E2_8222;
/// Most bytes the headers of one archive may take, all together: 200,000
/// entries need about half of it.
const MAX_HEADERS: u64 = 64 << 20;
const MAX_QUICK_HEADERS: u64 = 16 << 20;
const FILE_HEADER: u32 = 0x0A85_90E3;
/// The most an LZMA block's window takes (the library caps it there).
const MAX_LZMA_WINDOW: u64 = 256 << 20;
/// Most volumes of one set.
const MAX_VOLUMES: u32 = 1000;

/// A volume of a set, or the whole of an archive that is not split.
struct Volume {
    path: PathBuf,
    /// Where its part of the stream starts in the file.
    at: u64,
    /// And where that is in the whole stream.
    from: u64,
    len: u64,
}

/// What the start of a volume says.
struct Link {
    id: u32,
    prev: u32,
    next: u32,
    /// Where what follows its prefix starts.
    data: u64,
}

fn link_of(file: &mut File) -> io::Result<Option<Link>> {
    let mut start = [0u8; 14];
    if file.read_exact(&mut start).is_err() || &start[..4] != SIGN {
        return Ok(None);
    }
    let mut link = Link {
        id: u32::from_le_bytes([start[6], start[7], start[8], start[9]]),
        prev: 0,
        next: 0,
        data: 0,
    };
    let u32_of = |f: &mut File| -> io::Result<u32> {
        let mut b = [0; 4];
        f.read_exact(&mut b)?;
        Ok(u32::from_le_bytes(b))
    };
    // a prefix is a few parts at most
    for _ in 0..64 {
        let sign = u32_of(file)?;
        if sign == END {
            link.data = file.stream_position()?;
            return Ok(Some(link));
        }
        let mut flags = [0];
        file.read_exact(&mut flags)?;
        let size = if flags[0] & 1 != 0 {
            u64::from(u32_of(file)?)
        } else {
            let mut b = [0; 2];
            file.read_exact(&mut b)?;
            u64::from(u16::from_le_bytes(b))
        };
        let next = file.stream_position()?.saturating_add(size);
        if sign == SPLIT && size >= 8 {
            link.prev = u32_of(file)?;
            link.next = u32_of(file)?;
        }
        file.seek(SeekFrom::Start(next))?;
    }
    Ok(None)
}

fn missing(path: &Path, name: &str) -> String {
    read_err(
        path,
        crate::tr!(
            "분할 압축의 파일이 없음: {}",
            "A volume of the set is missing: {}",
            name
        ),
    )
}

fn other_set(path: &Path, name: &str) -> String {
    read_err(
        path,
        crate::tr!(
            "다른 분할 압축의 파일: {}",
            "Not a volume of this set: {}",
            name
        ),
    )
}

/// The volume at `path` (a regular file, not a link to one) and its start.
fn volume(path: &Path) -> Result<(u64, Option<Link>), String> {
    let mut file = open_regular(path)?;
    let len = file.metadata().map_err(|e| read_err(path, e))?.len();
    // (a cut or damaged start: no EGG)
    Ok((len, link_of(&mut file).ok().flatten()))
}

/// The files the archive at `path` is in, in order.
fn chain(path: &Path) -> Result<Vec<Volume>, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let regular = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_file());
    let number = volume_of(&name);
    let first = match number {
        Some(n) if n > 1 => {
            let one = volume_name(&name, 1).unwrap_or_default();
            let first = path.with_file_name(&one);
            if !regular(&first) {
                return Err(missing(path, &one));
            }
            first
        }
        _ => path.to_path_buf(),
    };
    let first_name = first
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let not_egg = || {
        read_err(
            path,
            crate::i18n::t(
                "EGG 파일이 아니거나 손상됨",
                "Not an EGG file, or a broken one",
            ),
        )
    };
    let (len, link) = volume(&first)?;
    let link = link.ok_or_else(not_egg)?;
    if link.prev != 0 {
        return Err(other_set(path, &first_name));
    }
    let mut set = vec![Volume {
        path: first.clone(),
        at: 0,
        from: 0,
        len,
    }];
    let (mut id, mut next, mut total) = (link.id, link.next, len);
    if next != 0 && volume_of(&first_name).is_none() {
        return Err(read_err(
            path,
            crate::i18n::t(
                "분할 EGG의 이름은 .vol1.egg 꼴이어야 함",
                "A split EGG has to be named like .vol1.egg",
            ),
        ));
    }
    for n in 2.. {
        if next == 0 {
            break;
        }
        let name = volume_name(&first_name, n).unwrap_or_default();
        let at = first.with_file_name(&name);
        if n > MAX_VOLUMES {
            return Err(read_err(
                path,
                crate::tr!(
                    "분할 압축의 파일이 너무 많음 (최대 {}개)",
                    "Too many volumes in the set (at most {})",
                    MAX_VOLUMES
                ),
            ));
        }
        if !regular(&at) {
            return Err(missing(path, &name));
        }
        let (len, link) = volume(&at)?;
        let Some(link) = link.filter(|l| l.id == next && l.prev == id) else {
            return Err(other_set(path, &name));
        };
        let data = len.saturating_sub(link.data);
        set.push(Volume {
            path: at,
            at: link.data,
            from: total,
            len: data,
        });
        total = total.saturating_add(data);
        (id, next) = (link.id, link.next);
    }
    if number.is_some_and(|n| n as usize > set.len()) {
        return Err(other_set(path, &name));
    }
    Ok(set)
}

pub(super) fn volumes(path: &Path) -> Result<Vec<PathBuf>, String> {
    Ok(chain(path)?.into_iter().map(|v| v.path).collect())
}

/// The volumes read as one stream, one file open at a time; fails once
/// `stop` says so.
struct Stream<'a> {
    set: Vec<Volume>,
    pos: u64,
    open: Option<(usize, File)>,
    stop: &'a dyn Fn() -> bool,
}

impl Read for Stream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other(cancelled_msg()));
        }
        let pos = self.pos;
        let Some(i) = self
            .set
            .iter()
            .position(|v| pos < v.from.saturating_add(v.len))
        else {
            return Ok(0);
        };
        let v = &self.set[i];
        let file = match &mut self.open {
            Some((n, f)) if *n == i => f,
            open => {
                let f = open_regular(&v.path).map_err(io::Error::other)?;
                &mut open.insert((i, f)).1
            }
        };
        file.seek(SeekFrom::Start(v.at + (pos - v.from)))?;
        let left = v.from + v.len - pos;
        let most = usize::try_from(left).map_or(buf.len(), |n| n.min(buf.len()));
        let n = file.read(&mut buf[..most])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for Stream<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let end = self.set.last().map_or(0, |v| v.from.saturating_add(v.len));
        let to = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => end.checked_add_signed(d),
        };
        self.pos = to.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        Ok(self.pos)
    }
}

/// What the parser takes while it lists an archive, counted over the whole of
/// it: the bytes, and the file headers it comes to (the library only hands
/// over the finished list).
pub(super) struct Counted<R> {
    inner: R,
    bytes: u64,
    entries: usize,
    open: bool,
}

impl<R> Counted<R> {
    pub(super) fn new(inner: R, bytes: u64, entries: usize) -> Self {
        Counted {
            inner,
            bytes,
            entries,
            open: false,
        }
    }

    /// The list is read: the data is not counted.
    pub(super) fn opened(&mut self) {
        self.open = true;
    }

    fn count(&mut self, n: usize) -> io::Result<()> {
        if self.open {
            return Ok(());
        }
        self.bytes = self.bytes.checked_sub(n as u64).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                crate::i18n::t("헤더가 너무 큼", "The headers are too big"),
            )
        })?;
        Ok(())
    }
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count(n)?;
        Ok(n)
    }

    // (the signatures are read with this)
    fn read_exact(&mut self, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_exact(buf)?;
        self.count(buf.len())?;
        if !self.open && *buf == FILE_HEADER.to_le_bytes() {
            self.entries = self
                .entries
                .checked_sub(1)
                .ok_or_else(|| io::Error::other(too_many_msg()))?;
        }
        Ok(())
    }
}

impl<R: Seek> Seek for Counted<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }

    fn stream_position(&mut self) -> io::Result<u64> {
        self.inner.stream_position()
    }
}

type Opened<'a> = EggArchive<Counted<BufReader<Stream<'a>>>>;

fn says(path: &Path, e: EggError) -> String {
    match e {
        EggError::UnsupportedEncryption(_) | EggError::PasswordNotSet => encrypted_msg(),
        e => read_err(path, e),
    }
}

fn open<'a>(
    path: &Path,
    cap: usize,
    headers: u64,
    stop: &'a dyn Fn() -> bool,
) -> Result<Opened<'a>, String> {
    let stream = Stream {
        set: chain(path)?,
        pos: 0,
        open: None,
        stop,
    };
    let reader = Counted::new(BufReader::new(stream), headers, cap);
    let mut archive = EggArchive::open(reader).map_err(|e| says(path, e))?;
    archive.reader.opened();
    if archive.entries.len() > cap {
        return Err(read_err(path, too_many_msg()));
    }
    Ok(archive)
}

/// A folder: marked so, or without data and either marked as Windows marks
/// one or named like one (what macegg writes).
fn is_folder(e: &EggFileEntry) -> bool {
    e.is_directory()
        || (e.blocks.is_empty()
            && e.uncompressed_size == 0
            && (e.file_attr & 0x10 != 0 || e.file_name.ends_with('/')))
}

pub(super) fn index(path: &Path, idx: &mut Index, quick: Option<Quick>) -> Result<(), String> {
    let none = || false;
    let (cap, headers, stop): (usize, u64, &dyn Fn() -> bool) = match quick {
        Some(q) => (q.cap, MAX_QUICK_HEADERS, q.stop),
        None => (MAX_ENTRIES, MAX_HEADERS, &none),
    };
    let archive = open(path, cap, headers, stop)?;
    for (i, e) in archive.entries.iter().enumerate() {
        let raw = RawEntry {
            name: e.file_name.clone(),
            kind: if is_folder(e) {
                NodeKind::Dir
            } else {
                NodeKind::File
            },
            size: e.uncompressed_size,
            // the files of a solid stream have none of their own
            packed: if archive.is_solid {
                0
            } else {
                e.compressed_size()
            },
            mtime: e.modified_time(),
            mode: 0,
            encrypted: e.is_encrypted(),
        };
        if !idx.add(i, &raw) {
            break;
        }
    }
    Ok(())
}

/// Whether decoding `blocks` (method, packed, unpacked) would hold more than
/// `limit`: the packed bytes of a whole solid stream, or of an LZMA block,
/// are read first, and LZMA has its window besides.
pub(super) fn over_memory(
    solid: bool,
    limit: u64,
    blocks: impl Iterator<Item = (CompressionMethod, u32, u32)>,
) -> bool {
    let window = |unpacked: u64| unpacked.saturating_add(1 << 16).min(MAX_LZMA_WINDOW);
    let (mut packed, mut unpacked, mut lzma) = (0u64, 0u64, false);
    for (method, p, u) in blocks {
        let is_lzma = method == CompressionMethod::Lzma;
        if solid {
            packed = packed.saturating_add(u64::from(p));
            unpacked = unpacked.saturating_add(u64::from(u));
            lzma |= is_lzma;
        } else if is_lzma && u64::from(p) + window(u64::from(u)) > limit {
            return true;
        }
    }
    solid && packed.saturating_add(if lzma { window(unpacked) } else { 0 }) > limit
}

/// Why the blocks of `entries` are not decoded at all: an unknown method, or
/// more of them than would be held in memory.
fn refused<'a>(
    entries: impl Iterator<Item = &'a EggFileEntry> + Clone,
    solid: bool,
) -> Option<String> {
    let blocks = entries.flat_map(|e| &e.blocks);
    for block in blocks.clone() {
        if let CompressionMethod::Unknown(n) = block.compression_method {
            return Some(crate::tr!(
                "지원하지 않는 압축 방식: {}",
                "Unsupported compression method: {}",
                n
            ));
        }
    }
    let sizes = blocks.map(|b| (b.compression_method, b.compressed_size, b.uncompressed_size));
    over_memory(solid, memory_limit(), sizes).then(memory_msg)
}

/// Takes the bytes `from..from + left` of what it is given, then stops.
struct Head<'a> {
    out: File,
    skip: u64,
    left: u64,
    done: bool,
    cancel: &'a AtomicBool,
}

impl Write for Head<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other(cancelled_msg()));
        }
        let skipped = self.skip.min(buf.len() as u64);
        self.skip -= skipped;
        let rest = &buf[skipped as usize..];
        let take = self.left.min(rest.len() as u64);
        self.out.write_all(&rest[..take as usize])?;
        self.left -= take;
        if self.left == 0 && self.skip == 0 {
            self.done = true;
            return Err(io::Error::other("enough"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The library checks the names it is handed; ours are checked already, and
/// it is only given somewhere to write.
fn plain_names(archive: &mut Opened) {
    for e in &mut archive.entries {
        e.file_name = "x".into();
    }
}

pub(super) fn head(
    path: &Path,
    ordinal: usize,
    max_bytes: u64,
    out: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let stop = || cancel.load(Ordering::Relaxed);
    if stop() {
        return Err(cancelled_msg());
    }
    let mut archive = open(path, MAX_ENTRIES, MAX_HEADERS, &stop)?;
    let entry = archive.entries.get(ordinal).ok_or_else(no_entry_msg)?;
    if is_folder(entry) {
        return Err(not_a_file_msg());
    }
    if entry.is_encrypted() {
        return Err(encrypted_msg());
    }
    let solid = archive.is_solid;
    let why = match solid {
        true => refused(archive.entries.iter(), true),
        false => refused(std::iter::once(entry), false),
    };
    if let Some(why) = why {
        return Err(read_err(path, why));
    }
    let size = entry.uncompressed_size;
    let before = archive.entries[..ordinal]
        .iter()
        .filter(|e| solid && !e.is_directory())
        .fold(0u64, |a, e| a.saturating_add(e.uncompressed_size));
    let mut head = Head {
        out: File::create(out).map_err(|e| format!("{}: {e}", out.display()))?,
        skip: before,
        left: size.min(max_bytes),
        done: false,
        cancel,
    };
    if head.left == 0 {
        return Ok(());
    }
    let read = if solid {
        plain_names(&mut archive);
        unegg::extract::pipe_entries(&mut archive, None, None, &mut head)
    } else {
        archive.extract_to(ordinal, &mut head, None)
    };
    match read {
        _ if stop() => Err(cancelled_msg()),
        _ if head.done => Ok(()),
        Ok(()) => Ok(()),
        Err(e) => Err(says(path, e)),
    }
}

/// One file of an EGG that is not solid being written.
struct Sink<'x, 'a, 'b> {
    x: &'x mut Extractor<'a>,
    item: &'b PlanItem,
    file: &'x mut Pending,
    basis: Basis,
    stopped: Option<Stop>,
}

impl Write for Sink<'_, '_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.x.put(self.item, self.file, &self.basis, buf) {
            Ok(()) => Ok(buf.len()),
            Err(stop) => {
                self.stopped = Some(stop);
                Err(io::Error::other("stopped"))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The one stream of a solid EGG cut into its files. A file is put at its
/// name only once every checksum over its bytes has been found right: the
/// library stops before it hands on what follows a wrong one.
struct Splitter<'x, 'a, 'p> {
    x: &'x mut Extractor<'a>,
    basis: Basis,
    /// The files of the stream in order: size, and what it is written as.
    spans: Vec<(u64, Option<&'p PlanItem>)>,
    /// Where each checksummed piece ends, ascending.
    checks: Vec<u64>,
    /// Bytes received.
    at: u64,
    span: usize,
    into: u64,
    file: Option<Pending>,
    /// Written whole, waiting for their checksum: where each ends.
    waiting: Vec<(u64, &'p PlanItem, Pending)>,
    stopped: Option<Stop>,
}

impl<'p> Splitter<'_, '_, 'p> {
    /// Put in place what ends at or before `checked`.
    fn release(&mut self, checked: u64) -> Result<(), Stop> {
        let n = self.waiting.partition_point(|w| w.0 <= checked);
        for (_, item, file) in self.waiting.drain(..n).collect::<Vec<_>>() {
            let held = match cfg!(windows) {
                true => None,
                false => File::open(&file.part).ok(),
            };
            self.x.commit(item, file, held)?;
        }
        Ok(())
    }

    fn take(&mut self, mut buf: &[u8]) -> Result<(), Stop> {
        if self.x.ctl.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        // what came before this has passed its checksums
        let passed = self.checks.partition_point(|c| *c <= self.at);
        if let Some(checked) = passed.checked_sub(1).map(|i| self.checks[i]) {
            self.release(checked)?;
        }
        while !buf.is_empty() {
            while self.spans.get(self.span).is_some_and(|s| s.0 == self.into) {
                (self.span, self.into) = (self.span + 1, 0);
            }
            let Some(&(size, item)) = self.spans.get(self.span) else {
                return Err(Stop::Fatal(
                    crate::i18n::t(
                        "압축이 선언된 크기보다 커서 중단함",
                        "Stopped, the archive is bigger than it says",
                    )
                    .into(),
                ));
            };
            let n = usize::try_from(size - self.into).map_or(buf.len(), |n| n.min(buf.len()));
            let (piece, rest) = buf.split_at(n);
            buf = rest;
            if let Some(item) = item {
                if self.into == 0 {
                    self.file = self.x.begin(item)?;
                }
                if let Some(file) = self.file.as_mut() {
                    self.x.put(item, file, &self.basis, piece)?;
                }
            }
            self.into += n as u64;
            self.at += n as u64;
            if self.into == size
                && let (Some(item), Some(mut file)) = (item, self.file.take())
            {
                self.x.seal(item, &file)?;
                file.out = None;
                self.waiting.push((self.at, item, file));
            }
        }
        Ok(())
    }
}

impl Write for Splitter<'_, '_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.take(buf) {
            Ok(()) => Ok(buf.len()),
            Err(stop) => {
                self.stopped = Some(stop);
                Err(io::Error::other("stopped"))
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Extractor<'_> {
    pub(super) fn egg(&mut self, path: &Path, plan: &Plan) -> Result<(), Stop> {
        // no volume of the set is ever written over
        self.volumes = volumes(path)?;
        // the reads of the library ask nothing but the stream
        let flag = self.ctl.stop_flag();
        let stop = move || flag.as_ref().is_some_and(|f| f.load(Ordering::Relaxed));
        let failed = |e: String| match stop() {
            true => Stop::Cancelled,
            false => Stop::Fatal(e),
        };
        let mut archive = open(path, MAX_ENTRIES, MAX_HEADERS, &stop).map_err(failed)?;
        let mut wanted: HashMap<usize, &PlanItem> = HashMap::new();
        for item in &plan.items {
            if self.ctl.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            match item.kind {
                NodeKind::Dir => self.make_dir(item)?,
                NodeKind::Link => self.skip_link(item),
                NodeKind::File if item.encrypted => self.skip_encrypted(item),
                NodeKind::File => match item.ordinal {
                    Some(o) if o < archive.entries.len() => {
                        wanted.insert(o, item);
                    }
                    _ => self.skip_missing(item),
                },
            }
        }
        let mut order: Vec<usize> = wanted.keys().copied().collect();
        order.sort_unstable();
        if archive.is_solid {
            let done = self.egg_solid(path, &mut archive, wanted, &order);
            return done.map_err(|e| match e {
                Stop::Fatal(e) => failed(e),
                e => e,
            });
        }
        for o in order {
            let item = wanted[&o];
            if let Some(why) = refused(std::iter::once(&archive.entries[o]), false) {
                self.skip(&item.rel, format!("{}: {why}", item.rel.display()));
                continue;
            }
            let Some(mut file) = self.begin(item)? else {
                continue;
            };
            let mut sink = Sink {
                x: self,
                item,
                file: &mut file,
                basis: Basis::Entry(item.packed),
                stopped: None,
            };
            let read = archive.extract_to(o, &mut sink, None);
            if let Some(stop) = sink.stopped {
                return Err(stop);
            }
            read.map_err(|e| failed(says(&file.target, e)))?;
            if file.written != item.size {
                return Err(Stop::Fatal(crate::tr!(
                    "항목이 선언된 크기보다 작음: {}",
                    "The entry is smaller than it says: {}",
                    item.rel.display()
                )));
            }
            self.end(item, file)?;
        }
        Ok(())
    }

    fn egg_solid(
        &mut self,
        path: &Path,
        archive: &mut Opened,
        mut wanted: HashMap<usize, &PlanItem>,
        order: &[usize],
    ) -> Result<(), Stop> {
        let packed = archive
            .entries
            .iter()
            .fold(0u64, |a, e| a.saturating_add(e.compressed_size()));
        let basis = Basis::Stream(Arc::new(AtomicU64::new(packed)));
        // an empty file needs nothing of the stream
        for o in order {
            if archive.entries[*o].uncompressed_size == 0
                && let Some(item) = wanted.remove(o)
            {
                self.write_file(item, &mut io::empty(), &basis)?;
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        if let Some(why) = refused(archive.entries.iter(), true) {
            for o in order {
                if let Some(item) = wanted.remove(o) {
                    self.skip(&item.rel, format!("{}: {why}", item.rel.display()));
                }
            }
            return Ok(());
        }
        let mut spans = Vec::new();
        let mut checks = Vec::new();
        let mut end = 0u64;
        for (i, e) in archive.entries.iter().enumerate() {
            if e.is_directory() {
                continue;
            }
            spans.push((e.uncompressed_size, wanted.get(&i).copied()));
            for b in &e.blocks {
                end = end.saturating_add(u64::from(b.uncompressed_size));
                checks.push(end);
            }
        }
        plain_names(archive);
        let mut split = Splitter {
            x: self,
            basis,
            spans,
            checks,
            at: 0,
            span: 0,
            into: 0,
            file: None,
            waiting: Vec::new(),
            stopped: None,
        };
        let read = unegg::extract::pipe_entries(archive, None, None, &mut split);
        if let Some(stop) = split.stopped.take() {
            return Err(stop);
        }
        read.map_err(|e| Stop::Fatal(says(path, e)))?;
        split.release(u64::MAX)
    }
}
