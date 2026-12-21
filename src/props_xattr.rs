//! Extended attributes for the properties popup (macOS and Linux).
//!
//! The name list parser and the value display are pure; [`list`] reads the
//! file's own attributes (never through a link) and is blocking: run it on a
//! worker.

/// Attributes listed at most; the rest is counted.
pub const MAX_ATTRS: usize = 32;
/// Values read only up to this many bytes (a larger one shows its size).
pub const MAX_VALUE_BYTES: usize = 4096;

/// One attribute: name, value size and the value when it is short text (or
/// a decoded macOS value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Xattr {
    pub name: String,
    pub size: usize,
    pub value: Option<String>,
}

/// What [`list`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub attrs: Vec<Xattr>,
    /// Attributes beyond [`MAX_ATTRS`].
    pub more: usize,
}

/// The NUL-terminated names `listxattr` returns.
pub fn parse_names(buf: &[u8]) -> Vec<String> {
    buf.split(|&b| b == 0)
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect()
}

const WHERE_FROMS: &str = "com.apple.metadata:kMDItemWhereFroms";

/// The value as text to show, or `None` when it is not short printable text.
pub fn describe_value(name: &str, bytes: &[u8]) -> Option<String> {
    if name == WHERE_FROMS
        && let Some(urls) = where_froms(bytes)
    {
        return Some(urls.join(", "));
    }
    // a value written as a C string carries its NUL
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    (!text.chars().any(char::is_control)).then(|| text.to_string())
}

/// URLs shown at most from one plist.
const MAX_URLS: usize = 16;

/// The URLs of a `kMDItemWhereFroms` binary plist (an array of strings).
/// Only what that value needs is parsed: a top array of ASCII and UTF-16
/// strings. Anything else, or any bad offset, is `None`.
pub fn where_froms(plist: &[u8]) -> Option<Vec<String>> {
    if plist.len() < 8 + 32 || !plist.starts_with(b"bplist00") {
        return None;
    }
    let trailer = &plist[plist.len() - 32..];
    let off_size = usize::from(trailer[6]);
    let ref_size = usize::from(trailer[7]);
    let count = be(&trailer[8..16])?;
    let top = be(&trailer[16..24])?;
    let table = be(&trailer[24..32])?;
    if !(1..=8).contains(&off_size) || !(1..=8).contains(&ref_size) || top >= count {
        return None;
    }
    let body_end = plist.len() - 32;
    let offset_of = |idx: usize| -> Option<usize> {
        if idx >= count {
            return None;
        }
        let at = table.checked_add(idx.checked_mul(off_size)?)?;
        let o = be(plist.get(at..at.checked_add(off_size)?)?)?;
        (o < body_end).then_some(o)
    };
    let (marker, mut at, n) = header(plist, offset_of(top)?, body_end)?;
    if marker >> 4 != 0xA || n > 1024 {
        return None;
    }
    let mut urls = Vec::new();
    for _ in 0..n.min(MAX_URLS) {
        let r = be(plist.get(at..at.checked_add(ref_size)?)?)?;
        at += ref_size;
        let (m, start, len) = header(plist, offset_of(r)?, body_end)?;
        let s = match m >> 4 {
            0x5 => {
                let stop = start.checked_add(len).filter(|e| *e <= body_end)?;
                String::from_utf8(plist.get(start..stop)?.to_vec()).ok()?
            }
            0x6 => {
                let stop = start
                    .checked_add(len.checked_mul(2)?)
                    .filter(|e| *e <= body_end)?;
                let raw = plist.get(start..stop)?;
                let units: Vec<u16> = raw
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                String::from_utf16(&units).ok()?
            }
            _ => return None,
        };
        if s.chars().any(char::is_control) {
            return None;
        }
        urls.push(s);
    }
    Some(urls)
}

/// A big-endian unsigned number of 1 to 8 bytes.
fn be(b: &[u8]) -> Option<usize> {
    if b.is_empty() || b.len() > 8 {
        return None;
    }
    let n = b.iter().fold(0u64, |a, &x| (a << 8) | u64::from(x));
    usize::try_from(n).ok()
}

/// An object's marker, where its data starts and its count (strings,
/// arrays): a count of 15 is followed by an integer object.
fn header(data: &[u8], at: usize, end: usize) -> Option<(u8, usize, usize)> {
    let marker = *data.get(at)?;
    let low = usize::from(marker & 0xF);
    if low != 0xF {
        // the inline count cannot reach past the data
        return (at + 1 + low <= end).then_some((marker, at + 1, low));
    }
    let int = *data.get(at + 1)?;
    if int >> 4 != 0x1 || int & 0xF > 3 {
        return None;
    }
    let w = 1usize << (int & 0xF);
    let n = be(data.get(at + 2..at + 2 + w)?)?;
    (at + 2 + w <= end).then_some((marker, at + 2 + w, n))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod sys {
    use std::ffi::CStr;

    /// `listxattr` of the file itself (never through a link): the byte count
    /// needed when `buf` is empty, else the bytes written.
    pub fn list(path: &CStr, buf: &mut [u8]) -> Result<usize, i32> {
        let (p, n) = if buf.is_empty() {
            (std::ptr::null_mut(), 0)
        } else {
            (buf.as_mut_ptr().cast(), buf.len())
        };
        // SAFETY: `path` is NUL-terminated; `p` is null with size 0 or `buf`.
        #[cfg(target_os = "macos")]
        let rc = unsafe { libc::listxattr(path.as_ptr(), p, n, libc::XATTR_NOFOLLOW) };
        #[cfg(target_os = "linux")]
        let rc = unsafe { libc::llistxattr(path.as_ptr(), p, n) };
        usize::try_from(rc).map_err(|_| std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }

    /// `getxattr`, same convention as [`list`].
    pub fn get(path: &CStr, name: &CStr, buf: &mut [u8]) -> Result<usize, i32> {
        let (p, n) = if buf.is_empty() {
            (std::ptr::null_mut(), 0)
        } else {
            (buf.as_mut_ptr().cast(), buf.len())
        };
        // SAFETY: both names are NUL-terminated; `p` is null with size 0 or `buf`.
        #[cfg(target_os = "macos")]
        let rc =
            unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), p, n, 0, libc::XATTR_NOFOLLOW) };
        #[cfg(target_os = "linux")]
        let rc = unsafe { libc::lgetxattr(path.as_ptr(), name.as_ptr(), p, n) };
        usize::try_from(rc).map_err(|_| std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
    }
}

/// The names as raw bytes (a name need not be UTF-8).
pub fn parse_names_raw(buf: &[u8]) -> Vec<Vec<u8>> {
    buf.split(|&b| b == 0)
        .filter(|n| !n.is_empty())
        .map(<[u8]>::to_vec)
        .collect()
}

/// Bytes of names read at most: a longer list does not fit the buffer
/// (`ERANGE` again and again), so it is shown as having none.
#[cfg(unix)]
const MAX_NAME_BYTES: usize = 64 * 1024;

/// The `listxattr` name buffer, asked for as `call` does (`&mut []` asks the
/// size). The list can change between the two calls: `ERANGE` asks again,
/// up to 3 times. Any other error is an empty list.
#[cfg(unix)]
pub fn read_names(call: &mut dyn FnMut(&mut [u8]) -> Result<usize, i32>) -> Vec<u8> {
    for _ in 0..3 {
        let need = match call(&mut []) {
            Ok(0) | Err(_) => return Vec::new(),
            Ok(n) => n,
        };
        let mut buf = vec![0u8; need.min(MAX_NAME_BYTES)];
        match call(&mut buf) {
            Ok(got) => {
                buf.truncate(got);
                return buf;
            }
            Err(e) if e == libc::ERANGE => {}
            Err(_) => return Vec::new(),
        }
    }
    Vec::new()
}

/// [`list`] with a chosen limit on the bytes of a value read.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn list_with(path: &std::path::Path, max_value: usize) -> Found {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
        return Found::default();
    };
    let buf = read_names(&mut |b: &mut [u8]| sys::list(&cpath, b));
    let mut names = parse_names_raw(&buf);
    names.sort();
    let more = names.len().saturating_sub(MAX_ATTRS);
    names.truncate(MAX_ATTRS);
    let attrs = names
        .into_iter()
        .filter_map(|raw| {
            // the exact bytes go back to the system; only the display is lossy
            let cname = CString::new(raw.clone()).ok()?;
            let name = String::from_utf8_lossy(&raw).into_owned();
            let size = sys::get(&cpath, &cname, &mut []).ok()?;
            // a value that changed between the two calls (`ERANGE`) simply
            // shows its size without the text
            let value = (size <= max_value)
                .then(|| {
                    let mut v = vec![0u8; size];
                    let n = if size == 0 {
                        0
                    } else {
                        sys::get(&cpath, &cname, &mut v).ok()?
                    };
                    v.truncate(n);
                    describe_value(&name, &v)
                })
                .flatten();
            Some(Xattr { name, size, value })
        })
        .collect();
    Found { attrs, more }
}

/// The extended attributes of `path` (a link itself, not its target). Any
/// error (not supported here, no permission) is "none".
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn list(path: &std::path::Path) -> Found {
    list_with(path, MAX_VALUE_BYTES)
}

/// [`list_with`]: not read on this system.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn list_with(path: &std::path::Path, max_value: usize) -> Found {
    let _ = (path, max_value);
    Found::default()
}

/// The extended attributes of `path`: not read on this system.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn list(path: &std::path::Path) -> Found {
    let _ = path;
    Found::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_split_at_nul_and_empties_dropped() {
        assert_eq!(
            parse_names("user.a\0com.apple.quarantine\0한글 이름\0".as_bytes()),
            vec!["user.a", "com.apple.quarantine", "한글 이름"]
        );
        assert_eq!(parse_names(b""), Vec::<String>::new());
        assert_eq!(parse_names(b"\0\0x\0\0"), vec!["x"]);
        // no final NUL: the last name still counts
        assert_eq!(parse_names(b"a\0b"), vec!["a", "b"]);
    }

    #[test]
    fn a_non_utf8_name_is_shown_lossy() {
        assert_eq!(parse_names(b"user.\xff\0"), vec!["user.\u{fffd}"]);
    }

    #[test]
    fn short_printable_text_is_shown_and_binary_is_not() {
        assert_eq!(
            describe_value("user.test", b"hello world"),
            Some("hello world".into())
        );
        assert_eq!(
            describe_value("user.k", "한글".as_bytes()),
            Some("한글".into())
        );
        assert_eq!(describe_value("user.b", b"\x00\x01\x02"), None);
        assert_eq!(describe_value("user.b", b"a\x1b[31m"), None);
        assert_eq!(describe_value("user.n", b"line\nbreak"), None);
        assert_eq!(describe_value("user.e", b""), Some(String::new()));
        assert_eq!(describe_value("user.f", b"\xff\xfe"), None);
    }

    #[test]
    fn a_trailing_nul_of_a_c_string_value_is_dropped() {
        assert_eq!(describe_value("user.c", b"text\0"), Some("text".into()));
    }

    #[test]
    fn the_quarantine_value_is_shown_as_its_text() {
        assert_eq!(
            describe_value("com.apple.quarantine", b"0083;5f1e2d3c;Safari;A1B2-C3D4"),
            Some("0083;5f1e2d3c;Safari;A1B2-C3D4".into())
        );
    }

    /// A binary plist of `["http://a.example/x", "https://b.example/ü"]`
    /// (the second one is UTF-16).
    fn plist() -> Vec<u8> {
        let mut b = b"bplist00".to_vec();
        let mut offs = Vec::new();
        // object 0: the array of refs 1 and 2
        offs.push(b.len());
        b.extend([0xA2, 1, 2]);
        // object 1: ASCII string
        offs.push(b.len());
        let s1 = b"http://a.example/x";
        b.extend([0x5F, 0x10, s1.len() as u8]); // 15+: the count follows as an int
        b.extend(s1);
        // object 2: UTF-16BE string
        offs.push(b.len());
        let s2: Vec<u16> = "https://b.example/ü".encode_utf16().collect();
        b.extend([0x6F, 0x10, s2.len() as u8]);
        for u in s2 {
            b.extend(u.to_be_bytes());
        }
        let table = b.len();
        for o in &offs {
            b.push(*o as u8);
        }
        // trailer: 6 unused, offset size, ref size, objects, top, table offset
        b.extend([0u8; 6]);
        b.extend([1, 1]);
        b.extend(3u64.to_be_bytes());
        b.extend(0u64.to_be_bytes());
        b.extend((table as u64).to_be_bytes());
        b
    }

    #[test]
    fn where_froms_reads_the_urls_of_a_binary_plist() {
        assert_eq!(
            where_froms(&plist()),
            Some(vec![
                "http://a.example/x".to_string(),
                "https://b.example/ü".to_string()
            ])
        );
    }

    #[test]
    fn where_froms_gives_up_on_anything_else() {
        assert_eq!(where_froms(b""), None);
        assert_eq!(where_froms(b"not a plist at all, really not......"), None);
        let mut cut = plist();
        cut.truncate(cut.len() - 5);
        assert_eq!(where_froms(&cut), None);
        // an offset pointing outside the data
        let mut bad = plist();
        let n = bad.len();
        bad[n - 1] = 0xff;
        assert_eq!(where_froms(&bad), None);
    }

    #[test]
    fn the_where_froms_value_is_shown_as_its_urls() {
        assert_eq!(
            describe_value("com.apple.metadata:kMDItemWhereFroms", &plist()),
            Some("http://a.example/x, https://b.example/ü".into())
        );
    }

    #[test]
    fn raw_names_keep_their_bytes() {
        assert_eq!(
            parse_names_raw(b"user.\xff\0user.a\0\0"),
            vec![b"user.\xff".to_vec(), b"user.a".to_vec()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_name_list_that_changed_between_the_calls_is_asked_again() {
        let mut calls = 0;
        let got = read_names(&mut |buf: &mut [u8]| {
            calls += 1;
            match calls {
                1 => Ok(4),             // size
                2 => Err(libc::ERANGE), // it grew meanwhile
                3 => Ok(8),             // size again
                _ => {
                    buf[..8].copy_from_slice(b"user.a\0b\0"[..8].try_into().unwrap());
                    Ok(8)
                }
            }
        });
        assert_eq!(got, b"user.a\0b\0"[..8].to_vec());
        assert_eq!(calls, 4);
    }

    #[cfg(unix)]
    #[test]
    fn the_name_list_gives_up_after_three_tries_and_on_other_errors() {
        let mut calls = 0;
        let got = read_names(&mut |buf: &mut [u8]| {
            calls += 1;
            if buf.is_empty() {
                Ok(4)
            } else {
                Err(libc::ERANGE)
            }
        });
        assert!(got.is_empty());
        assert_eq!(calls, 6, "3 tries of size + read");
        assert!(read_names(&mut |_| Err(libc::EPERM)).is_empty());
        assert!(read_names(&mut |_| Ok(0)).is_empty());
    }

    #[test]
    fn an_object_whose_length_runs_past_the_data_is_refused() {
        assert_eq!(header(&[0x53, 1, 2, 3], 0, 2), None);
        assert_eq!(header(&[0x53, 1, 2, 3], 0, 4), Some((0x53, 1, 3)));
    }

    /// `ok`: whether `setxattr` worked. Linux must support `user.*` here;
    /// elsewhere a file system without them skips the test.
    #[cfg(unix)]
    fn supported(ok: bool) -> bool {
        if !ok {
            if cfg!(target_os = "linux") {
                panic!("user xattrs must work on a Linux test file system");
            }
            eprintln!("skipped: no xattr support here");
        }
        ok
    }

    #[cfg(unix)]
    mod real {
        use super::*;
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        fn set(path: &std::path::Path, name: &str, value: &[u8]) -> bool {
            let p = CString::new(path.as_os_str().as_bytes()).unwrap();
            let n = CString::new(name).unwrap();
            // SAFETY: valid NUL-terminated strings and a buffer of `len` bytes.
            #[cfg(target_os = "macos")]
            let rc = unsafe {
                libc::setxattr(
                    p.as_ptr(),
                    n.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                    0,
                )
            };
            #[cfg(not(target_os = "macos"))]
            let rc = unsafe {
                libc::setxattr(
                    p.as_ptr(),
                    n.as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            };
            rc == 0
        }

        #[test]
        fn list_reads_names_sizes_and_short_values() {
            let t = tempfile::tempdir().unwrap();
            let f = t.path().join("with xattr 한글'q.txt");
            std::fs::write(&f, "x").unwrap();
            if !supported(set(&f, "user.test", b"hello")) {
                return;
            }
            assert!(set(&f, "user.bin", &[0, 1, 2, 3]));
            assert!(set(&f, "user.mid", &[b'a'; 100]));
            let found = list(&f);
            let get = |n: &str| found.attrs.iter().find(|a| a.name == n).cloned();
            assert_eq!(
                get("user.test"),
                Some(Xattr {
                    name: "user.test".into(),
                    size: 5,
                    value: Some("hello".into())
                })
            );
            assert_eq!(get("user.bin").unwrap().size, 4);
            assert_eq!(get("user.bin").unwrap().value, None);
            assert_eq!(get("user.mid").unwrap().value, Some("a".repeat(100)));
            assert_eq!(found.more, 0);
        }

        #[test]
        fn a_value_over_the_limit_shows_its_size_only() {
            let t = tempfile::tempdir().unwrap();
            let f = t.path().join("big");
            std::fs::write(&f, "x").unwrap();
            if !supported(set(&f, "user.big", &[b'a'; 100])) {
                return;
            }
            let got = list_with(&f, 64);
            let big = got.attrs.iter().find(|a| a.name == "user.big").unwrap();
            assert_eq!((big.size, big.value.as_deref()), (100, None));
            let got = list_with(&f, 100);
            let big = got.attrs.iter().find(|a| a.name == "user.big").unwrap();
            assert_eq!(big.value.as_deref().map(str::len), Some(100));
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn a_name_that_is_not_utf8_is_listed_with_its_value() {
            let t = tempfile::tempdir().unwrap();
            let f = t.path().join("odd");
            std::fs::write(&f, "x").unwrap();
            let p = CString::new(f.as_os_str().as_bytes()).unwrap();
            let n = CString::new(&b"user.\xff"[..]).unwrap();
            // SAFETY: valid C strings and a 2-byte value.
            let rc = unsafe { libc::setxattr(p.as_ptr(), n.as_ptr(), b"ok".as_ptr().cast(), 2, 0) };
            if !supported(rc == 0) {
                return;
            }
            let got = list(&f);
            let a = got
                .attrs
                .iter()
                .find(|a| a.name == "user.\u{fffd}")
                .expect("listed");
            assert_eq!((a.size, a.value.as_deref()), (2, Some("ok")));
        }

        #[test]
        fn list_caps_the_count_and_says_how_many_more() {
            let t = tempfile::tempdir().unwrap();
            let f = t.path().join("many");
            std::fs::write(&f, "x").unwrap();
            if !supported(set(&f, "user.n0", b"v")) {
                return;
            }
            for i in 1..(MAX_ATTRS + 5) {
                assert!(set(&f, &format!("user.n{i}"), b"v"));
            }
            let found = list(&f);
            let user = found.attrs.len() + found.more;
            assert!(user >= MAX_ATTRS + 5);
            assert_eq!(found.attrs.len(), MAX_ATTRS);
            assert!(found.more >= 5);
        }

        #[test]
        fn list_of_a_plain_file_or_a_missing_path_is_empty() {
            let t = tempfile::tempdir().unwrap();
            let f = t.path().join("plain");
            std::fs::write(&f, "x").unwrap();
            assert!(list(&f).attrs.iter().all(|a| !a.name.starts_with("user.")));
            assert_eq!(list(&t.path().join("nope")), Found::default());
        }

        #[test]
        fn list_does_not_follow_a_link() {
            let t = tempfile::tempdir().unwrap();
            let f = t.path().join("target");
            std::fs::write(&f, "x").unwrap();
            if !supported(set(&f, "user.test", b"hello")) {
                return;
            }
            let l = t.path().join("link");
            std::os::unix::fs::symlink(&f, &l).unwrap();
            assert!(list(&l).attrs.iter().all(|a| a.name != "user.test"));
        }
    }
}
