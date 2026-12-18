//! Comparing two files: a line diff for text, a streaming byte compare for
//! binary and very large files. Pure logic and plain `Read`s, no UI; the
//! compare view runs [`compare_files`] on a worker thread.
//!
//! Text is decoded as lossy UTF-8 (the viewer has no other decoder either), so
//! CP949 / UTF-16 files compare by their raw bytes mapped to replacement
//! characters.

use std::io::Read;
use std::path::Path;

/// Files bigger than this (each) are compared by bytes, not by lines.
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// A NUL in this many leading bytes marks a file as binary.
pub const SNIFF: usize = 8 * 1024;
/// A line diff gives up refining after this long (similar returns a coarser,
/// still correct, result).
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// One numbered line of one side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    /// 1-based line number.
    pub no: usize,
    /// The line without its ending.
    pub text: String,
}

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

/// One aligned row of the side-by-side view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub kind: Kind,
    pub left: Option<Cell>,
    pub right: Option<Cell>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineDiff {
    pub rows: Vec<Row>,
    /// Index of the first row of every changed block.
    pub hunks: Vec<usize>,
    pub added: usize,
    pub removed: usize,
    /// The files also differ in how their lines end (LF / CRLF / final newline).
    pub eol_differs: bool,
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
}

/// Split text into lines without their endings (`\n` or `\r\n`). `""` has no
/// lines and `"a\n"` has one.
fn split_lines(text: &str) -> Vec<&str> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    if text.is_empty() {
        return Vec::new();
    }
    body.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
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
    use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};
    let (a, b) = (split_lines(old), split_lines(new));
    let deadline = std::time::Instant::now().checked_add(DEADLINE);
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &a, &b, deadline);
    let mut rows: Vec<Row> = Vec::new();
    let (mut added, mut removed) = (0, 0);
    let cell = |side: &[&str], i: usize| Cell {
        no: i + 1,
        text: side[i].to_string(),
    };
    for op in ops {
        let (tag, old_r, new_r) = op.as_tag_tuple();
        match tag {
            DiffTag::Equal => {
                for (i, j) in old_r.zip(new_r) {
                    rows.push(Row {
                        kind: Kind::Equal,
                        left: Some(cell(&a, i)),
                        right: Some(cell(&b, j)),
                    });
                }
            }
            DiffTag::Delete | DiffTag::Insert | DiffTag::Replace => {
                removed += old_r.len();
                added += new_r.len();
                let paired = old_r.len().min(new_r.len());
                for k in 0..old_r.len().max(new_r.len()) {
                    let l = (k < old_r.len()).then(|| cell(&a, old_r.start + k));
                    let r = (k < new_r.len()).then(|| cell(&b, new_r.start + k));
                    let kind = match (&l, &r) {
                        (Some(_), Some(_)) => Kind::Replace,
                        (Some(_), None) => Kind::Delete,
                        _ => Kind::Insert,
                    };
                    debug_assert!(k >= paired || kind == Kind::Replace);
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
            hunks.push(i);
        }
        in_hunk = changed;
    }
    let eol_differs = eol_signature(old) != eol_signature(new);
    if hunks.is_empty() {
        return if old == new {
            Outcome::Same
        } else {
            Outcome::EolOnly
        };
    }
    Outcome::Lines(LineDiff {
        rows,
        hunks,
        added,
        removed,
        eol_differs,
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

/// Compare two byte streams; see [`ByteCmp`].
pub fn compare_bytes<A: Read, B: Read>(mut a: A, mut b: B) -> std::io::Result<ByteCmp> {
    const CHUNK: usize = 64 * 1024;
    let (mut ba, mut bb) = (vec![0u8; CHUNK], vec![0u8; CHUNK]);
    let mut offset = 0u64;
    loop {
        let (na, nb) = (fill(&mut a, &mut ba)?, fill(&mut b, &mut bb)?);
        let common = na.min(nb);
        if let Some(i) = (0..common).find(|&i| ba[i] != bb[i]) {
            return Ok(ByteCmp::DiffersAt(offset + i as u64));
        }
        if na != nb {
            return Ok(ByteCmp::DiffersAt(offset + common as u64));
        }
        if na == 0 {
            return Ok(ByteCmp::Same);
        }
        offset += na as u64;
    }
}

fn open_regular(p: &Path) -> Result<(std::fs::File, u64), String> {
    let meta = std::fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{}: {}",
            p.display(),
            crate::i18n::t("일반 파일이 아님", "not a regular file")
        ));
    }
    let f = std::fs::File::open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok((f, meta.len()))
}

fn stream(a: &Path, b: &Path, why: Why) -> Result<Outcome, String> {
    let io = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let (fa, fb) = (
        std::fs::File::open(a).map_err(|e| io(a, e))?,
        std::fs::File::open(b).map_err(|e| io(b, e))?,
    );
    let cmp = compare_bytes(fa, fb).map_err(|e| io(a, e))?;
    Ok(Outcome::Bytes(why, cmp))
}

/// Compare two regular files. Files over `cap` bytes or with a NUL near the
/// start are compared by bytes.
pub fn compare_files(a: &Path, b: &Path, cap: u64) -> Result<Outcome, String> {
    let ((fa, la), (fb, lb)) = (open_regular(a)?, open_regular(b)?);
    if la > cap || lb > cap {
        return stream(a, b, Why::Large);
    }
    // `take` guards against a file that grew since `metadata`
    let read = |f: std::fs::File, p: &Path| -> Result<Vec<u8>, String> {
        let mut v = Vec::new();
        f.take(cap + 1)
            .read_to_end(&mut v)
            .map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(v)
    };
    let (da, db) = (read(fa, a)?, read(fb, b)?);
    if da.len() as u64 > cap || db.len() as u64 > cap {
        return stream(a, b, Why::Large);
    }
    let binary = |d: &[u8]| d[..d.len().min(SNIFF)].contains(&0);
    if binary(&da) || binary(&db) {
        let cmp = compare_bytes(&da[..], &db[..]).map_err(|e| e.to_string())?;
        return Ok(Outcome::Bytes(Why::Binary, cmp));
    }
    if da == db {
        return Ok(Outcome::Same);
    }
    let (ta, tb) = (String::from_utf8_lossy(&da), String::from_utf8_lossy(&db));
    Ok(match diff_text(&ta, &tb) {
        // lossy decoding can make different bytes look equal
        Outcome::Same => {
            let cmp = compare_bytes(&da[..], &db[..]).map_err(|e| e.to_string())?;
            Outcome::Bytes(Why::Encoding, cmp)
        }
        other => other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn lines(o: &Outcome) -> &LineDiff {
        match o {
            Outcome::Lines(l) => l,
            other => panic!("not a line diff: {other:?}"),
        }
    }

    fn kinds(d: &LineDiff) -> Vec<Kind> {
        d.rows.iter().map(|r| r.kind).collect()
    }

    fn text(c: &Option<Cell>) -> Option<(usize, &str)> {
        c.as_ref().map(|c| (c.no, c.text.as_str()))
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
        assert_eq!(text(&d.rows[1].left), Some((2, "b")));
        assert_eq!(text(&d.rows[1].right), Some((2, "X")));
        assert_eq!(d.hunks, [1]);
        assert_eq!((d.added, d.removed), (1, 1));
        assert!(!d.eol_differs);
    }

    #[test]
    fn an_inserted_line_has_only_a_right_side() {
        let o = diff_text("a\nc\n", "a\nb\nc\n");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Equal, Kind::Insert, Kind::Equal]);
        assert_eq!(d.rows[1].left, None);
        assert_eq!(text(&d.rows[1].right), Some((2, "b")));
        assert_eq!(text(&d.rows[2].left), Some((2, "c")));
        assert_eq!(text(&d.rows[2].right), Some((3, "c")));
        assert_eq!((d.added, d.removed), (1, 0));
    }

    #[test]
    fn a_deleted_line_has_only_a_left_side() {
        let o = diff_text("a\nb\nc\n", "a\nc\n");
        let d = lines(&o);
        assert_eq!(kinds(d), [Kind::Equal, Kind::Delete, Kind::Equal]);
        assert_eq!(text(&d.rows[1].left), Some((2, "b")));
        assert_eq!(d.rows[1].right, None);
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
        assert_eq!(text(&d.rows[1].left), Some((2, "세계")));
        assert_eq!(text(&d.rows[1].right), Some((2, "세상")));
    }

    #[test]
    fn byte_compare_reports_the_first_differing_offset_from_zero() {
        let same = compare_bytes(Cursor::new(b"abc"), Cursor::new(b"abc")).unwrap();
        assert_eq!(same, ByteCmp::Same);
        let at = compare_bytes(Cursor::new(b"abcd"), Cursor::new(b"abXd")).unwrap();
        assert_eq!(at, ByteCmp::DiffersAt(2));
        let first = compare_bytes(Cursor::new(b"a"), Cursor::new(b"b")).unwrap();
        assert_eq!(first, ByteCmp::DiffersAt(0));
    }

    #[test]
    fn byte_compare_handles_a_prefix_and_empty_files() {
        let p = compare_bytes(Cursor::new(b"abc"), Cursor::new(b"abcde")).unwrap();
        assert_eq!(p, ByteCmp::DiffersAt(3));
        let p = compare_bytes(Cursor::new(b"abcde"), Cursor::new(b"abc")).unwrap();
        assert_eq!(p, ByteCmp::DiffersAt(3));
        let e = compare_bytes(Cursor::new(b""), Cursor::new(b"")).unwrap();
        assert_eq!(e, ByteCmp::Same);
        let e = compare_bytes(Cursor::new(b""), Cursor::new(b"x")).unwrap();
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
        let r = compare_bytes(Cursor::new(&a), Trickle(&b)).unwrap();
        assert_eq!(r, ByteCmp::DiffersAt(70_001));
        let r = compare_bytes(Trickle(b"ab"), Cursor::new(b"abc")).unwrap();
        assert_eq!(r, ByteCmp::DiffersAt(2));
        let r = compare_bytes(Trickle(b"same"), Cursor::new(b"same")).unwrap();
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
        let o = compare_files(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Binary, ByteCmp::DiffersAt(4)));
        let (_t, a, b) = two(b"ab\0cd", b"ab\0cd");
        let o = compare_files(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Binary, ByteCmp::Same));
        // one binary side is enough
        let (_t, a, b) = two(b"text\n", b"te\0xt\n");
        let o = compare_files(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Binary, ByteCmp::DiffersAt(2)));
    }

    #[test]
    fn a_nul_after_the_sniffed_bytes_does_not_make_a_file_binary() {
        let mut a = vec![b'x'; SNIFF];
        a.extend_from_slice(b"\0\n");
        let (_t, pa, pb) = two(&a, &a);
        assert_eq!(compare_files(&pa, &pb, MAX_BYTES).unwrap(), Outcome::Same);
        let mut b = a.clone();
        b[0] = b'y';
        let (_t, pa, pb) = two(&a, &b);
        assert!(matches!(
            compare_files(&pa, &pb, MAX_BYTES).unwrap(),
            Outcome::Lines(_)
        ));
    }

    #[test]
    fn files_over_the_cap_are_compared_by_bytes() {
        let (_t, a, b) = two(b"line1\nline2\n", b"line1\nlineX\n");
        let o = compare_files(&a, &b, 8).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Large, ByteCmp::DiffersAt(10)));
        // one file over the cap is enough
        let (_t, a, b) = two(b"x\n", b"x\nmore text\n");
        let o = compare_files(&a, &b, 5).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Large, ByteCmp::DiffersAt(2)));
        // at the cap it is still a line diff
        let (_t, a, b) = two(b"a\n", b"b\n");
        assert!(matches!(
            compare_files(&a, &b, 2).unwrap(),
            Outcome::Lines(_)
        ));
    }

    #[test]
    fn text_files_diff_by_lines_and_equal_ones_are_the_same() {
        let (_t, a, b) = two("가\n나\n".as_bytes(), "가\n다\n".as_bytes());
        let o = compare_files(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(lines(&o).hunks, [1]);
        let (_t, a, b) = two("가\n".as_bytes(), "가\n".as_bytes());
        assert_eq!(compare_files(&a, &b, MAX_BYTES).unwrap(), Outcome::Same);
        let (_t, a, b) = two(b"a\r\n", b"a\n");
        assert_eq!(compare_files(&a, &b, MAX_BYTES).unwrap(), Outcome::EolOnly);
    }

    #[test]
    fn invalid_utf8_that_decodes_alike_is_still_not_reported_as_the_same() {
        let (_t, a, b) = two(b"ok\n\xff\n", b"ok\n\xfe\n");
        let o = compare_files(&a, &b, MAX_BYTES).unwrap();
        assert_eq!(o, Outcome::Bytes(Why::Encoding, ByteCmp::DiffersAt(3)));
    }

    #[test]
    fn a_folder_or_a_missing_file_is_an_error() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, "x").unwrap();
        assert!(compare_files(t.path(), &f, MAX_BYTES).is_err());
        assert!(compare_files(&f, &t.path().join("nope"), MAX_BYTES).is_err());
    }
}
