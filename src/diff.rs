//! Comparing two files: a line diff for text, a streaming byte compare for
//! binary and very large files. Pure logic and plain `Read`s, no UI; the
//! compare view runs [`compare_files`] on a worker thread.
//!
//! Text is decoded as lossy UTF-8 (the viewer has no other decoder either), so
//! CP949 / UTF-16 files compare by their raw bytes mapped to replacement
//! characters.

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Files bigger than this (each) are compared by bytes, not by lines.
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// More lines than this (either file) also go to the byte compare: every row
/// costs memory in the view.
pub const MAX_LINES: usize = 1_000_000;
/// A NUL in this many leading bytes marks a file as binary.
pub const SNIFF: usize = 8 * 1024;
/// A byte compare reads at most the size seen at open plus this much (a file
/// that grows, or one that turns out endless, must not loop forever).
pub const STREAM_SLACK: u64 = 1024 * 1024;
const CHUNK: usize = 64 * 1024;
/// A line diff gives up refining after this long (similar returns a coarser,
/// still correct, result).
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);
/// "No line on this side" in a [`Row`].
pub const NONE: u32 = u32::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Equal,
    /// Only on the left.
    Delete,
    /// Only on the right.
    Insert,
    /// Different lines facing each other.
    Replace,
}

/// One aligned row of the side-by-side view: indices of the lines of each
/// side ([`NONE`] when that side has none). The text stays in the
/// [`LineDiff`]'s two buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
    pub kind: Kind,
    pub left: u32,
    pub right: u32,
}

/// The two decoded files and how they line up. Texts are held once; rows and
/// line tables are 4 / 8 byte indices into them. Text over 4 GiB is not
/// supported (the callers cap it far lower).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineDiff {
    pub rows: Vec<Row>,
    /// Index of the first row of every changed block.
    pub hunks: Vec<u32>,
    pub added: usize,
    pub removed: usize,
    /// The files also differ in how their lines end (LF / CRLF / final newline).
    pub eol_differs: bool,
    old: String,
    new: String,
    old_lines: Vec<(u32, u32)>,
    new_lines: Vec<(u32, u32)>,
}

impl LineDiff {
    /// `(1-based line number, text)` of the left side of `row`.
    pub fn left(&self, row: &Row) -> Option<(usize, &str)> {
        line_at(&self.old, &self.old_lines, row.left)
    }

    pub fn right(&self, row: &Row) -> Option<(usize, &str)> {
        line_at(&self.new, &self.new_lines, row.right)
    }

    /// Draw the lines of the sides named (left, right) with the values of a
    /// `.env` file hidden. The rows stay as the real lines gave them.
    pub fn mask(&mut self, sides: [bool; 2]) {
        let files = [
            (&mut self.old, &mut self.old_lines),
            (&mut self.new, &mut self.new_lines),
        ];
        for ((text, table), hide) in files.into_iter().zip(sides) {
            if hide {
                let lines: Vec<String> = table
                    .iter()
                    .map(|&(s, e)| text[s as usize..e as usize].to_string())
                    .collect();
                let masked = crate::envfile::mask_lines(&lines);
                *text = masked.iter().flat_map(|l| [l.as_str(), "\n"]).collect();
                *table = line_table(text);
            }
        }
    }

    /// Number of lines of the left / right file.
    pub fn left_len(&self) -> usize {
        self.old_lines.len()
    }

    pub fn right_len(&self) -> usize {
        self.new_lines.len()
    }
}

fn line_at<'a>(text: &'a str, table: &[(u32, u32)], i: u32) -> Option<(usize, &'a str)> {
    if i == NONE {
        return None;
    }
    let (s, e) = *table.get(i as usize)?;
    Some((i as usize + 1, &text[s as usize..e as usize]))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Binary,
    Large,
    /// Text whose bytes differ but decode (lossily) to the same characters.
    Encoding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteCmp {
    Same,
    /// The first byte that differs, counted from 0; when one file is a prefix
    /// of the other this is the shorter length.
    DiffersAt(u64),
    /// They differ, and the place is not told: it is inside a hidden value.
    Differs,
    /// Nothing differed in what was read, but a size limit stopped the read:
    /// the file grew (or never ends), so it cannot be called the same.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Byte for byte equal.
    Same,
    /// The same lines; only the line endings differ.
    EolOnly,
    Lines(LineDiff),
    /// Not shown as lines.
    Bytes(Why, ByteCmp),
    /// Stopped by the user; nobody reads this.
    Cancelled,
}

/// A text offset / row index as the compact `u32` the tables hold.
fn u(n: usize) -> u32 {
    debug_assert!(n < NONE as usize, "{n} does not fit the u32 tables");
    n as u32
}

/// `(start, end)` of every line, without its ending (`\n` or `\r\n`). `""`
/// has no lines and `"a\n"` has one.
fn line_table(text: &str) -> Vec<(u32, u32)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    while start < bytes.len() {
        let nl = bytes[start..].iter().position(|&b| b == b'\n');
        let (mut end, next) = match nl {
            Some(i) => (start + i, start + i + 1),
            None => (bytes.len(), bytes.len()),
        };
        if end > start && bytes[end - 1] == b'\r' && nl.is_some() {
            end -= 1;
        }
        out.push((u(start), u(end)));
        start = next;
    }
    out
}

/// The two byte strings have the same lines once endings are ignored.
fn same_raw_lines(a: &[u8], b: &[u8]) -> bool {
    let (ta, tb) = (raw_lines(a), raw_lines(b));
    ta.len() == tb.len() && ta.iter().zip(&tb).all(|(x, y)| x == y)
}

fn raw_lines(d: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut rest = d;
    while !rest.is_empty() {
        match rest.iter().position(|&b| b == b'\n') {
            Some(i) => {
                let line = &rest[..i];
                out.push(line.strip_suffix(b"\r").unwrap_or(line));
                rest = &rest[i + 1..];
            }
            None => {
                out.push(rest);
                break;
            }
        }
    }
    out
}

/// Split text into lines without their endings.
#[cfg(test)]
fn split_lines(text: &str) -> Vec<&str> {
    line_table(text)
        .into_iter()
        .map(|(s, e)| &text[s as usize..e as usize])
        .collect()
}

/// Line-ending signature: (any CRLF, any bare LF, ends with a newline).
fn eol_signature(text: &str) -> (bool, bool, bool) {
    let (mut crlf, mut lf) = (false, false);
    let mut prev = 0u8;
    for &b in text.as_bytes() {
        if b == b'\n' {
            if prev == b'\r' {
                crlf = true;
            } else {
                lf = true;
            }
        }
        prev = b;
    }
    (crlf, lf, text.ends_with('\n'))
}

/// Line diff of two texts.
pub fn diff_text(old: &str, new: &str) -> Outcome {
    diff_strings(old.to_string(), new.to_string(), &AtomicBool::new(false))
}

/// Line diff taking the texts over (they stay in the result). `cancel` is
/// only looked at around the diff: similar offers no hook inside it, so a
/// cancel takes effect when it ends, which [`DEADLINE`] bounds.
pub fn diff_strings(old: String, new: String, cancel: &AtomicBool) -> Outcome {
    use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};
    let (old_lines, new_lines) = (line_table(&old), line_table(&new));
    // the line diff below holds no line of either file by more than a u32
    debug_assert!(old_lines.len().max(new_lines.len()) < NONE as usize);
    let ops = {
        fn slice<'a>(text: &'a str, t: &[(u32, u32)]) -> Vec<&'a str> {
            t.iter()
                .map(|&(s, e)| &text[s as usize..e as usize])
                .collect()
        }
        let (a, b) = (slice(&old, &old_lines), slice(&new, &new_lines));
        let deadline = std::time::Instant::now().checked_add(DEADLINE);
        capture_diff_slices_deadline(Algorithm::Myers, &a, &b, deadline)
    };
    if cancel.load(Ordering::Relaxed) {
        return Outcome::Cancelled;
    }
    let mut rows: Vec<Row> = Vec::with_capacity(old_lines.len().max(new_lines.len()));
    let (mut added, mut removed) = (0, 0);
    for op in ops {
        let (tag, old_r, new_r) = op.as_tag_tuple();
        match tag {
            DiffTag::Equal => {
                for (i, j) in old_r.zip(new_r) {
                    rows.push(Row {
                        kind: Kind::Equal,
                        left: u(i),
                        right: u(j),
                    });
                }
            }
            DiffTag::Delete | DiffTag::Insert | DiffTag::Replace => {
                removed += old_r.len();
                added += new_r.len();
                for k in 0..old_r.len().max(new_r.len()) {
                    let l = if k < old_r.len() {
                        u(old_r.start + k)
                    } else {
                        NONE
                    };
                    let r = if k < new_r.len() {
                        u(new_r.start + k)
                    } else {
                        NONE
                    };
                    let kind = match (l == NONE, r == NONE) {
                        (false, false) => Kind::Replace,
                        (false, true) => Kind::Delete,
                        _ => Kind::Insert,
                    };
                    rows.push(Row {
                        kind,
                        left: l,
                        right: r,
                    });
                }
            }
        }
    }
    let mut hunks = Vec::new();
    let mut in_hunk = false;
    for (i, r) in rows.iter().enumerate() {
        let changed = r.kind != Kind::Equal;
        if changed && !in_hunk {
            hunks.push(u(i));
        }
        in_hunk = changed;
    }
    if hunks.is_empty() {
        return if old == new {
            Outcome::Same
        } else {
            Outcome::EolOnly
        };
    }
    let eol_differs = eol_signature(&old) != eol_signature(&new);
    Outcome::Lines(LineDiff {
        rows,
        hunks,
        added,
        removed,
        eol_differs,
        old,
        new,
        old_lines,
        new_lines,
    })
}

/// Fill `buf` as far as the stream goes (a short read is not the end).
fn fill<R: Read>(r: &mut R, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

/// Compare two byte streams; see [`ByteCmp`]. `None` when `cancel` was set
/// (checked every chunk).
pub fn compare_bytes<A: Read, B: Read>(
    mut a: A,
    mut b: B,
    cancel: &AtomicBool,
) -> std::io::Result<Option<ByteCmp>> {
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    let mut offset = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let (na, nb) = (fill(&mut a, &mut ba)?, fill(&mut b, &mut bb)?);
        let common = na.min(nb);
        if let Some(i) = (0..common).find(|&i| ba[i] != bb[i]) {
            return Ok(Some(ByteCmp::DiffersAt(offset + i as u64)));
        }
        if na != nb {
            return Ok(Some(ByteCmp::DiffersAt(offset + common as u64)));
        }
        if na == 0 {
            return Ok(Some(ByteCmp::Same));
        }
        offset += na as u64;
    }
}

/// [`compare_bytes`] of two size-limited readers.
fn compare_limited<A: Read, B: Read>(
    a: std::io::Take<A>,
    b: std::io::Take<B>,
    cancel: &AtomicBool,
) -> std::io::Result<Option<ByteCmp>> {
    let (mut a, mut b) = (a, b);
    let r = compare_bytes(&mut a, &mut b, cancel)?;
    Ok(match r {
        // equal so far, but a limit cut the read short
        Some(ByteCmp::Same) if a.limit() == 0 || b.limit() == 0 => Some(ByteCmp::Unknown),
        other => other,
    })
}

/// Why a path cannot be compared, if it cannot.
fn reject(is_file: bool, offline: bool) -> Option<&'static str> {
    if !is_file {
        Some(crate::i18n::t("일반 파일이 아님", "not a regular file"))
    } else if offline {
        Some(crate::i18n::t(
            "내려받지 않은 클라우드 파일, 패널에서 F3로 먼저 열면 내려받음",
            "not downloaded, F3 in the panel downloads it",
        ))
    } else {
        None
    }
}

/// Undo `O_NONBLOCK` once the handle is known to be a regular file.
#[cfg(unix)]
fn clear_nonblock(f: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let fd = f.as_raw_fd();
    // SAFETY: fcntl on a descriptor `f` owns, with no pointer arguments
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Open `p` once and check the opened handle: a regular file, not a cloud
/// placeholder. Opening never blocks (a FIFO swapped in meanwhile).
pub(crate) fn open_regular(p: &Path) -> Result<(std::fs::File, u64), String> {
    let asks = crate::cloud::Asks::UNBIDDEN;
    open_regular_with(p, asks.path, asks.opened)
}

/// [`open_regular`] with what tells that a file is not downloaded.
fn open_regular_with(
    p: &Path,
    before: &dyn Fn(&Path) -> bool,
    away: &dyn Fn(&std::fs::Metadata) -> bool,
) -> Result<(std::fs::File, u64), String> {
    let err = |e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    // reading a placeholder downloads it, and so may opening it
    // the reason first: a title cuts the long path, not it
    let cloud = || {
        format!(
            "{}: {}",
            reject(true, true).unwrap_or_default(),
            p.display()
        )
    };
    let asks = crate::cloud::Asks {
        path: before,
        opened: away,
    };
    let (f, meta) = crate::cloud::open_here(p, &asks).map_err(|why| match why {
        crate::cloud::Refused::NotDownloaded => cloud(),
        crate::cloud::Refused::NotRegular => err(&reject(false, false).unwrap_or_default()),
        crate::cloud::Refused::Io(e) => err(&e),
    })?;
    // a regular file: reads may block again like any other
    #[cfg(unix)]
    clear_nonblock(&f).map_err(|e| err(&e))?;
    Ok((f, meta.len()))
}

/// Remembers that a reader failed, so the error can name its file.
struct Track<'a, R> {
    inner: R,
    failed: &'a std::cell::Cell<bool>,
}

impl<R: Read> Read for Track<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf).inspect_err(|_| self.failed.set(true))
    }
}

/// Byte compare of two opened files from their start, reading at most their
/// size at open plus [`STREAM_SLACK`] each.
fn stream(
    (mut fa, la, pa): (std::fs::File, u64, &Path),
    (mut fb, lb, pb): (std::fs::File, u64, &Path),
    why: Why,
    cancel: &AtomicBool,
) -> Result<Outcome, String> {
    use std::io::{Seek, SeekFrom};
    let seek = |f: &mut std::fs::File, p: &Path| {
        f.seek(SeekFrom::Start(0))
            .map_err(|e| format!("{}: {e}", p.display()))
    };
    seek(&mut fa, pa)?;
    seek(&mut fb, pb)?;
    let (xa, xb) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
    let ra = Read::take(
        Track {
            inner: fa,
            failed: &xa,
        },
        la + STREAM_SLACK,
    );
    let rb = Read::take(
        Track {
            inner: fb,
            failed: &xb,
        },
        lb + STREAM_SLACK,
    );
    match compare_limited(ra, rb, cancel) {
        Ok(Some(cmp)) => Ok(Outcome::Bytes(why, cmp)),
        Ok(None) => Ok(Outcome::Cancelled),
        Err(e) => {
            let p = if xb.get() && !xa.get() { pb } else { pa };
            Err(format!("{}: {e}", p.display()))
        }
    }
}

/// Read at most `cap + 1` bytes of an opened file; `None` when cancelled.
fn read_capped(
    f: &std::fs::File,
    p: &Path,
    cap: u64,
    cancel: &AtomicBool,
) -> Result<Option<Vec<u8>>, String> {
    let mut r = Read::take(f, cap.saturating_add(1));
    let mut v = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = Read::by_ref(&mut r)
            .take(1 << 20)
            .read_to_end(&mut v)
            .map_err(|e| format!("{}: {e}", p.display()))?;
        if n == 0 {
            return Ok(Some(v));
        }
    }
}

/// Compare two regular files. Files over `cap` bytes (or [`MAX_LINES`]
/// lines), or with a NUL near the start, are compared by bytes. `cancel` is
/// checked between steps and while reading; a cancelled compare returns
/// [`Outcome::Cancelled`].
pub fn compare_files(a: &Path, b: &Path, cap: u64, cancel: &AtomicBool) -> Result<Outcome, String> {
    let ((fa, la), (fb, lb)) = (open_regular(a)?, open_regular(b)?);
    if la > cap || lb > cap {
        return stream((fa, la, a), (fb, lb, b), Why::Large, cancel);
    }
    // `take` guards against a file that grew since it was opened
    let Some(da) = read_capped(&fa, a, cap, cancel)? else {
        return Ok(Outcome::Cancelled);
    };
    let Some(db) = read_capped(&fb, b, cap, cancel)? else {
        return Ok(Outcome::Cancelled);
    };
    if da.len() as u64 > cap || db.len() as u64 > cap {
        return stream((fa, la, a), (fb, lb, b), Why::Large, cancel);
    }
    compare_data(da, db, cancel)
}

/// Compare two contents that are in memory (each within [`MAX_BYTES`]), with
/// the outcomes of [`compare_files`].
pub fn compare_data(da: Vec<u8>, db: Vec<u8>, cancel: &AtomicBool) -> Result<Outcome, String> {
    let binary = |d: &[u8]| d[..d.len().min(SNIFF)].contains(&0);
    let lines = |d: &[u8]| d.iter().filter(|&&c| c == b'\n').count();
    if binary(&da) || binary(&db) {
        return match compare_bytes(&da[..], &db[..], cancel).map_err(|e| e.to_string())? {
            Some(cmp) => Ok(Outcome::Bytes(Why::Binary, cmp)),
            None => Ok(Outcome::Cancelled),
        };
    }
    if da == db {
        return Ok(Outcome::Same);
    }
    if lines(&da) > MAX_LINES || lines(&db) > MAX_LINES {
        // both are in memory already
        return match compare_bytes(&da[..], &db[..], cancel).map_err(|e| e.to_string())? {
            Some(cmp) => Ok(Outcome::Bytes(Why::Large, cmp)),
            None => Ok(Outcome::Cancelled),
        };
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(Outcome::Cancelled);
    }
    // invalid UTF-8 decodes lossily; then the raw bytes are kept to report
    // differences the decoded text hides
    let lossy = std::str::from_utf8(&da).is_err() || std::str::from_utf8(&db).is_err();
    let raw = lossy.then(|| (da.clone(), db.clone()));
    let decode = |d: Vec<u8>| match String::from_utf8(d) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    let out = diff_strings(decode(da), decode(db), cancel);
    Ok(match (out, raw) {
        // the raw lines are equal too: only the endings differ
        (Outcome::EolOnly, Some((ra, rb))) if same_raw_lines(&ra, &rb) => Outcome::EolOnly,
        // different bytes, same decoded lines: not just line endings
        (Outcome::Same | Outcome::EolOnly, Some((ra, rb))) => {
            match compare_bytes(&ra[..], &rb[..], cancel).map_err(|e| e.to_string())? {
                Some(cmp) => Outcome::Bytes(Why::Encoding, cmp),
                None => Outcome::Cancelled,
            }
        }
        (out, _) => out,
    })
}

/// What [`read_here`] read.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Taken {
    Bytes(Vec<u8>),
    /// Over the limit.
    TooLarge,
    Cancelled,
}

/// The content of a regular file that is on this computer (a cloud file is
/// not downloaded for it), up to `cap` bytes.
pub(crate) fn read_here(p: &Path, cap: u64, cancel: &AtomicBool) -> Result<Taken, String> {
    let (f, len) = open_regular(p)?;
    if len > cap {
        return Ok(Taken::TooLarge);
    }
    Ok(match read_capped(&f, p, cap, cancel)? {
        None => Taken::Cancelled,
        Some(d) if d.len() as u64 > cap => Taken::TooLarge,
        Some(d) => Taken::Bytes(d),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn nc() -> AtomicBool {
        AtomicBool::new(false)
    }

    fn cb<A: Read, B: Read>(a: A, b: B) -> ByteCmp {
        compare_bytes(a, b, &nc()).unwrap().unwrap()
    }

    fn cf(a: &Path, b: &Path, cap: u64) -> Result<Outcome, String> {
        compare_files(a, b, cap, &nc())
    }

    /// `(line no, text)` of the left / right side of row `i`.
    fn l(d: &LineDiff, i: usize) -> Option<(usize, &str)> {
        d.left(&d.rows[i])
    }

    fn r(d: &LineDiff, i: usize) -> Option<(usize, &str)> {
        d.right(&d.rows[i])
    }

    fn lines(o: &Outcome) -> &LineDiff {
        match o {
            Outcome::Lines(l) => l,
            other => panic!("not a line diff: {other:?}"),
        }
    }

    fn kinds(d: &LineDiff) -> Vec<Kind> {
        d.rows.iter().map(|r| r.kind).collect()
    }

    #[test]
    fn contents_in_memory_compare_like_files() {
        let t = tempfile::tempdir().unwrap();
        let (a, b) = (t.path().join("a"), t.path().join("b"));
        for (x, y) in [
            (&b"one\ntwo\n"[..], &b"one\nTWO\n"[..]),
            (b"same\n", b"same\n"),
            (b"", b"new\n"),
            (b"a\nb\n", b"a\r\nb\r\n"),
            (b"a\0b", b"a\0c"),
            (b"\xff\n", b"\xfe\n"),
        ] {
            std::fs::write(&a, x).unwrap();
            std::fs::write(&b, y).unwrap();
            assert_eq!(
                compare_data(x.to_vec(), y.to_vec(), &nc()),
                cf(&a, &b, MAX_BYTES),
                "{x:?} {y:?}"
            );
        }
        let stop = AtomicBool::new(true);
        assert_eq!(
            compare_data(b"a\n".to_vec(), b"b\n".to_vec(), &stop),
            Ok(Outcome::Cancelled)
        );
    }

    #[test]
    fn a_file_is_read_up_to_a_limit() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a");
        std::fs::write(&p, b"12345").unwrap();
        assert_eq!(read_here(&p, 5, &nc()), Ok(Taken::Bytes(b"12345".to_vec())));
        assert_eq!(read_here(&p, 4, &nc()), Ok(Taken::TooLarge));
        assert_eq!(
            read_here(&p, 5, &AtomicBool::new(true)),
            Ok(Taken::Cancelled)
        );
        assert!(read_here(t.path(), 5, &nc()).is_err(), "a folder");
        assert!(read_here(&t.path().join("no"), 5, &nc()).is_err());
    }

    #[test]
    fn splits_lines_without_their_endings() {
        assert!(split_lines("").is_empty());
        assert_eq!(split_lines("a\n"), ["a"]);
        assert_eq!(split_lines("a"), ["a"]);
        assert_eq!(split_lines("a\r\nb\n\nc"), ["a", "b", "", "c"]);
        assert_eq!(split_lines("\n"), [""]);
        assert_eq!(split_lines("a\rb\n"), ["a\rb"], "a lone CR is content");
    }

    #[test]
    fn identical_text_is_the_same() {
        assert_eq!(diff_text("a\nb\n", "a\nb\n"), Outcome::Same);
        assert_eq!(diff_text("", ""), Outcome::Same);
    }

    #[test]
    fn one_changed_line_is_one_replace_row_and_one_hunk() {
        let o = diff_text("a\nb\nc\n", "a\nX\nc\n");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Equal, Kind::Replace, Kind::Equal]);
        assert_eq!(l(d, 1), Some((2, "b")));
        assert_eq!(r(d, 1), Some((2, "X")));
        assert_eq!(d.hunks, [1]);
        assert_eq!((d.added, d.removed), (1, 1));
        assert!(!d.eol_differs);
    }

    #[test]
    fn an_inserted_line_has_only_a_right_side() {
        let o = diff_text("a\nc\n", "a\nb\nc\n");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Equal, Kind::Insert, Kind::Equal]);
        assert_eq!(l(d, 1), None);
        assert_eq!(r(d, 1), Some((2, "b")));
        assert_eq!(l(d, 2), Some((2, "c")));
        assert_eq!(r(d, 2), Some((3, "c")));
        assert_eq!((d.added, d.removed), (1, 0));
    }

    #[test]
    fn a_deleted_line_has_only_a_left_side() {
        let o = diff_text("a\nb\nc\n", "a\nc\n");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Equal, Kind::Delete, Kind::Equal]);
        assert_eq!(l(d, 1), Some((2, "b")));
        assert_eq!(r(d, 1), None);
        assert_eq!((d.added, d.removed), (0, 1));
    }

    #[test]
    fn a_replace_of_unequal_lengths_pairs_then_leaves_the_rest_alone() {
        let o = diff_text("a\nb1\nb2\nb3\nz\n", "a\nX\nz\n");
        let d = lines(&o);
        assert_eq!(
            kinds(d),
            [
                Kind::Equal,
                Kind::Replace,
                Kind::Delete,
                Kind::Delete,
                Kind::Equal
            ]
        );
        assert_eq!(d.hunks, [1], "one block, however many rows");
        assert_eq!((d.added, d.removed), (1, 3));
    }

    #[test]
    fn separate_blocks_are_separate_hunks() {
        let o = diff_text("a\nb\nc\nd\ne\n", "A\nb\nc\nd\nE\n");
        let d = lines(&o);
        assert_eq!(d.hunks, [0, 4]);
    }

    #[test]
    fn crlf_against_lf_only_is_reported_as_line_endings_only() {
        assert_eq!(diff_text("a\r\nb\r\n", "a\nb\n"), Outcome::EolOnly);
        // a missing final newline is a line-ending difference too
        assert_eq!(diff_text("a\nb", "a\nb\n"), Outcome::EolOnly);
    }

    #[test]
    fn line_ending_differences_are_kept_next_to_real_changes() {
        let o = diff_text("a\r\nb\r\n", "a\nX\n");
        let d = lines(&o);
        assert_eq!(d.hunks, [1]);
        assert!(d.eol_differs, "a CRLF file with an edit must not hide it");
        let o = diff_text("a\nb\n", "a\nX\n");
        assert!(!lines(&o).eol_differs);
    }

    #[test]
    fn empty_against_non_empty() {
        let o = diff_text("", "a\nb\n");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Insert, Kind::Insert]);
        assert_eq!((d.added, d.removed), (2, 0));
        assert_eq!(d.hunks, [0]);
        let o = diff_text("a\n", "");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Delete]);
        assert_eq!((d.added, d.removed), (0, 1));
    }

    #[test]
    fn korean_text_diffs_by_line() {
        let o = diff_text("안녕\n세계\n", "안녕\n세상\n");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Equal, Kind::Replace]);
        assert_eq!(l(d, 1), Some((2, "세계")));
        assert_eq!(r(d, 1), Some((2, "세상")));
    }

    #[test]
    fn byte_compare_reports_the_first_differing_offset_from_zero() {
        let same = cb(Cursor::new(b"abc"), Cursor::new(b"abc"));
        assert_eq!(same, ByteCmp::Same);
        let at = cb(Cursor::new(b"abcd"), Cursor::new(b"abXd"));
        assert_eq!(at, ByteCmp::DiffersAt(2));
        let first = cb(Cursor::new(b"a"), Cursor::new(b"b"));
        assert_eq!(first, ByteCmp::DiffersAt(0));
    }

    #[test]
    fn byte_compare_handles_a_prefix_and_empty_files() {
        let p = cb(Cursor::new(b"abc"), Cursor::new(b"abcde"));
        assert_eq!(p, ByteCmp::DiffersAt(3));
        let p = cb(Cursor::new(b"abcde"), Cursor::new(b"abc"));
        assert_eq!(p, ByteCmp::DiffersAt(3));
        let e = cb(Cursor::new(b""), Cursor::new(b""));
        assert_eq!(e, ByteCmp::Same);
        let e = cb(Cursor::new(b""), Cursor::new(b"x"));
        assert_eq!(e, ByteCmp::DiffersAt(0));
    }

    /// A reader that returns one byte per call.
    struct Trickle<'a>(&'a [u8]);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some((&first, rest)) = self.0.split_first() else {
                return Ok(0);
            };
            if buf.is_empty() {
                return Ok(0);
            }
            buf[0] = first;
            self.0 = rest;
            Ok(1)
        }
    }

    #[test]
    fn byte_compare_survives_short_reads_and_crosses_chunks() {
        let a = vec![7u8; 100_000];
        let mut b = a.clone();
        b[70_001] = 8;
        let r = cb(Cursor::new(&a), Trickle(&b));
        assert_eq!(r, ByteCmp::DiffersAt(70_001));
        let r = cb(Trickle(b"ab"), Cursor::new(b"abc"));
        assert_eq!(r, ByteCmp::DiffersAt(2));
        let r = cb(Trickle(b"same"), Cursor::new(b"same"));
        assert_eq!(r, ByteCmp::Same);
    }

    fn two(a: &[u8], b: &[u8]) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let (pa, pb) = (t.path().join("한글 a's.txt"), t.path().join("b c.txt"));
        std::fs::write(&pa, a).unwrap();
        std::fs::write(&pb, b).unwrap();
        (t, pa, pb)
    }

    #[test]
    fn files_with_a_nul_are_compared_by_bytes() {
        let (_t, a, b) = two(b"ab\0cd", b"ab\0cX");
        let o = cf(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Binary, ByteCmp::DiffersAt(4)));
        let (_t, a, b) = two(b"ab\0cd", b"ab\0cd");
        let o = cf(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Binary, ByteCmp::Same));
        // one binary side is enough
        let (_t, a, b) = two(b"text\n", b"te\0xt\n");
        let o = cf(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Binary, ByteCmp::DiffersAt(2)));
    }

    #[test]
    fn a_nul_after_the_sniffed_bytes_does_not_make_a_file_binary() {
        let mut a = vec![b'x'; SNIFF];
        a.extend_from_slice(b"\0\n");
        let (_t, pa, pb) = two(&a, &a);
        assert_eq!(cf(&pa, &pb, MAX_BYTES).unwrap(), Outcome::Same);
        let mut b = a.clone();
        b[0] = b'y';
        let (_t, pa, pb) = two(&a, &b);
        assert!(matches!(
            cf(&pa, &pb, MAX_BYTES).unwrap(),
            Outcome::Lines(_)
        ));
    }

    #[test]
    fn files_over_the_cap_are_compared_by_bytes() {
        let (_t, a, b) = two(b"line1\nline2\n", b"line1\nlineX\n");
        let o = cf(&a, &b, 8).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Large, ByteCmp::DiffersAt(10)));
        // one file over the cap is enough
        let (_t, a, b) = two(b"x\n", b"x\nmore text\n");
        let o = cf(&a, &b, 5).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Large, ByteCmp::DiffersAt(2)));
        // at the cap it is still a line diff
        let (_t, a, b) = two(b"a\n", b"b\n");
        assert!(matches!(cf(&a, &b, 2).unwrap(), Outcome::Lines(_)));
    }

    #[test]
    fn text_files_diff_by_lines_and_equal_ones_are_the_same() {
        let (_t, a, b) = two("가\n나\n".as_bytes(), "가\n다\n".as_bytes());
        let o = cf(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(lines(&o).hunks, [1]);
        let (_t, a, b) = two("가\n".as_bytes(), "가\n".as_bytes());
        assert_eq!(cf(&a, &b, MAX_BYTES).unwrap(), Outcome::Same);
        let (_t, a, b) = two(b"a\r\n", b"a\n");
        assert_eq!(cf(&a, &b, MAX_BYTES).unwrap(), Outcome::EolOnly);
    }

    #[test]
    fn invalid_utf8_that_decodes_alike_is_still_not_reported_as_the_same() {
        let (_t, a, b) = two(b"ok\n\xff\n", b"ok\n\xfe\n");
        let o = cf(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Encoding, ByteCmp::DiffersAt(3)));
    }

    #[test]
    fn a_folder_or_a_missing_file_is_an_error() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, "x").unwrap();
        assert!(cf(t.path(), &f, MAX_BYTES).is_err());
        let e = cf(&f, &t.path().join("nope"), MAX_BYTES).unwrap_err();
        assert!(e.contains("nope"), "the error names the file: {e}");
        let e = cf(t.path(), &f, MAX_BYTES).unwrap_err();
        assert!(e.contains(&t.path().display().to_string()), "{e}");
    }

    #[test]
    fn a_stopped_byte_compare_returns_none_even_on_endless_streams() {
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&cancel);
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            flag.store(true, Ordering::Relaxed);
        });
        // two endless equal streams: only the flag can end this
        let r = compare_bytes(std::io::repeat(0), std::io::repeat(0), &cancel).unwrap();
        assert_eq!(r, None);
        stopper.join().unwrap();
    }

    #[test]
    fn a_cancelled_compare_of_files_is_reported_as_cancelled() {
        let (_t, a, b) = two(b"a\n", b"b\n");
        let stop = AtomicBool::new(true);
        assert_eq!(
            compare_files(&a, &b, MAX_BYTES, &stop).unwrap(),
            Outcome::Cancelled
        );
        let (_t, a, b) = two(b"x\0", b"y\0");
        assert_eq!(
            compare_files(&a, &b, MAX_BYTES, &stop).unwrap(),
            Outcome::Cancelled
        );
        assert_eq!(compare_files(&a, &b, 1, &stop).unwrap(), Outcome::Cancelled);
    }

    #[test]
    fn a_bounded_stream_ends_even_when_the_file_never_does() {
        // what `stream` wraps each file in: size at open plus the slack
        let a = Read::take(std::io::repeat(0), 10 + STREAM_SLACK);
        let b = Read::take(std::io::repeat(0), 10 + STREAM_SLACK);
        assert_eq!(cb(a, b), ByteCmp::Same);
    }

    #[cfg(unix)]
    #[test]
    fn a_device_is_not_a_regular_file_and_is_never_read() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, "x").unwrap();
        let e = cf(Path::new("/dev/zero"), &f, MAX_BYTES).unwrap_err();
        assert!(e.contains("/dev/zero"), "{e}");
    }

    #[test]
    fn rejects_non_files_and_cloud_placeholders_with_a_reason() {
        crate::i18n::set_lang(crate::i18n::Lang::En);
        assert_eq!(reject(false, false), Some("not a regular file"));
        assert_eq!(
            reject(true, true),
            Some("not downloaded, F3 in the panel downloads it")
        );
        assert_eq!(reject(true, false), None);
    }

    struct Failing;
    impl Read for Failing {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("boom"))
        }
    }

    #[test]
    fn a_read_error_remembers_which_side_failed() {
        let (xa, xb) = (std::cell::Cell::new(false), std::cell::Cell::new(false));
        let a = Track {
            inner: Cursor::new(b"abc"),
            failed: &xa,
        };
        let b = Track {
            inner: Failing,
            failed: &xb,
        };
        assert!(compare_bytes(a, b, &nc()).is_err());
        assert!(xb.get() && !xa.get());
    }

    #[test]
    fn differing_invalid_bytes_with_other_line_endings_are_an_encoding_difference() {
        let (_t, a, b) = two(b"ok\xff\r\n", b"ok\xfe\n");
        let o = cf(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Encoding, ByteCmp::DiffersAt(2)));
    }

    #[test]
    fn too_many_lines_go_to_the_byte_compare() {
        let n = MAX_LINES + 1;
        let (a, mut b) = (vec![b'\n'; n], vec![b'\n'; n]);
        b[n - 1] = b'x';
        let (_t, pa, pb) = two(&a, &b);
        let o = cf(&pa, &pb, MAX_BYTES).unwrap();
        assert_eq!(
            o,
            Outcome::Bytes(Why::Large, ByteCmp::DiffersAt(n as u64 - 1))
        );
    }

    #[test]
    fn rows_are_indices_into_one_copy_of_each_text() {
        let o = diff_text("a\nb\n", "a\nX\n");
        let d = lines(&o);
        assert!(std::mem::size_of::<Row>() <= 12, "rows own no strings");
        assert_eq!((d.left_len(), d.right_len()), (2, 2));
        assert_eq!(d.left(&d.rows[0]), Some((1, "a")));
    }

    #[test]
    fn crlf_to_lf_of_a_non_utf8_file_is_still_only_line_endings() {
        // a CP949 file converted from CRLF to LF: the raw lines are equal
        let (_t, a, b) = two(b"\xb0\xa1\r\nok\r\n", b"\xb0\xa1\nok\n");
        assert_eq!(cf(&a, &b, MAX_BYTES).unwrap(), Outcome::EolOnly);
        let (_t, a, b) = two(b"\xff\r\n", b"\xff\n");
        assert_eq!(cf(&a, &b, MAX_BYTES).unwrap(), Outcome::EolOnly);
    }

    #[test]
    fn a_limited_stream_that_hits_its_limit_is_not_called_the_same() {
        let nc = nc();
        let ok = compare_limited(
            Read::take(Cursor::new(b"abc"), 10),
            Read::take(Cursor::new(b"abc"), 10),
            &nc,
        )
        .unwrap();
        assert_eq!(ok, Some(ByteCmp::Same));
        let endless = compare_limited(
            Read::take(std::io::repeat(0), 100),
            Read::take(std::io::repeat(0), 100),
            &nc,
        )
        .unwrap();
        assert_eq!(endless, Some(ByteCmp::Unknown));
        // a difference before the limit is still found
        let diff = compare_limited(
            Read::take(Cursor::new(b"abc"), 3),
            Read::take(Cursor::new(b"abX"), 3),
            &nc,
        )
        .unwrap();
        assert_eq!(diff, Some(ByteCmp::DiffersAt(2)));
    }

    #[cfg(unix)]
    #[test]
    fn the_opened_handle_is_left_blocking() {
        use std::os::fd::AsRawFd;
        let (_t, a, _b) = two(b"x", b"y");
        let (f, _) = open_regular(&a).unwrap();
        // SAFETY: plain fcntl query on a descriptor we own
        let flags = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(flags & libc::O_NONBLOCK, 0, "O_NONBLOCK was left on");
    }

    #[test]
    fn a_file_that_is_not_downloaded_is_refused_before_it_is_read() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("한 글 it's.txt");
        std::fs::write(&p, "x").unwrap();
        // told by the path before it is opened, or by the handle after
        for (before, handle) in [(true, false), (false, true)] {
            let why = open_regular_with(&p, &|_| before, &|_| handle).unwrap_err();
            // the reason comes first: a title cuts the long path, not it
            let want = reject(true, true).unwrap();
            assert!(why.starts_with(want), "{why}");
            assert!(want.contains("F3"), "{want}");
            // the path follows after a colon: not a second one
            assert!(!want.contains(':'), "{want}");
        }
        assert!(open_regular_with(&p, &|_| false, &|_| false).is_ok());
    }
}
