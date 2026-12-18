//! Windows downloads: the tar stream from the server is unpacked in this
//! process instead of by tar.exe, which turns decomposed (NFD) names into
//! composed ones (HDIR-132) and reads names in the code page. Each name is
//! kept as it was sent, or refused when Windows would read it as another
//! item.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The program name that stands for [`unpack`] in a command line: a pipe
/// whose reading side is `[UNTAR, stage]` is unpacked into `stage` here.
pub const UNTAR: &str = "hdir:untar";

/// Whether one part of a name the server sent is a Windows name that means
/// just that item: no `\`, `:` (a stream of another file), wildcard or
/// control character, no device name such as `CON` or `com1.txt`, and no
/// trailing dot or space (Win32 would drop it).
pub fn windows_part_ok(part: &str) -> bool {
    if part.is_empty() || part.ends_with(['.', ' ']) {
        return false;
    }
    if part
        .chars()
        .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = part.split('.').next().unwrap_or(part).trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    };
    !(matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT"))
}

/// The entry name `raw` as a path under the stage: `None` for the stage
/// itself (`./`), an error for a name that is not UTF-8, leaves the stage
/// (`..`) or is no plain Windows name ([`windows_part_ok`]).
pub fn stage_path(raw: &[u8]) -> Result<Option<PathBuf>, String> {
    let name = std::str::from_utf8(raw).map_err(|_| {
        crate::tr!(
            "이름이 UTF-8이 아니라 Windows에서 받을 수 없음: {}",
            "Cannot receive on Windows, the name is not UTF-8: {}",
            String::from_utf8_lossy(raw)
        )
    })?;
    let mut p = PathBuf::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            _ if part == ".." || !windows_part_ok(part) => {
                return Err(crate::tr!(
                    "Windows에서 그대로 만들 수 없는 이름이라 받지 않음: {}",
                    "Not received, Windows cannot make this name as it is: {}",
                    name
                ));
            }
            _ => p.push(part),
        }
    }
    Ok((!p.as_os_str().is_empty()).then_some(p))
}

/// Stops reading once `cancel` is set.
struct Cancellable<'a, R> {
    inner: R,
    cancel: &'a AtomicBool,
}

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        self.inner.read(buf)
    }
}

/// Unpack the tar stream `src` into the folder `dst`, entry by entry: every
/// name checked first ([`stage_path`]), links kept as links, times kept,
/// a file without write permission made read-only. Nothing is written
/// outside `dst`, also not through a link unpacked before.
pub fn unpack(src: impl Read, dst: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let cancelled = || crate::i18n::t("취소됨", "Cancelled").to_string();
    let failed = |e: io::Error| {
        crate::tr!(
            "받은 묶음을 풀 수 없음: {e}",
            "Cannot unpack what was received: {e}"
        )
    };
    let mut ar = tar::Archive::new(Cancellable { inner: src, cancel });
    ar.set_preserve_mtime(true);
    ar.set_unpack_xattrs(false);
    let entries = ar.entries().map_err(failed)?;
    for e in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let mut e = match e {
            Ok(e) => e,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(cancelled()),
            Err(e) => return Err(failed(e)),
        };
        let kind = e.header().entry_type();
        let Some(rel) = stage_path(&e.path_bytes())? else {
            continue;
        };
        use tar::EntryType as T;
        match kind {
            T::Regular | T::Continuous | T::Directory | T::Symlink => {}
            T::Link => {
                // a hard link names an item of this same stream
                let to = e.link_name_bytes().unwrap_or_default();
                if stage_path(&to)?.is_none() {
                    return Err(failed(io::Error::other("a hard link to nothing")));
                }
            }
            _ => {
                return Err(crate::tr!(
                    "Windows에서 만들 수 없는 종류의 항목이라 받지 않음: {}",
                    "Not received, Windows cannot make this kind of item: {}",
                    rel.display()
                ));
            }
        }
        match e.unpack_in(dst) {
            Ok(true) => {}
            Ok(false) => {
                return Err(failed(io::Error::other(format!(
                    "outside the folder: {}",
                    rel.display()
                ))));
            }
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(cancelled()),
            Err(e) => return Err(failed(e)),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A tar stream of `(name, kind, data or link target)`, names written
    /// as they are (no checks, as a server's tar would).
    fn archive(items: &[(&[u8], tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, kind, data) in items {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(*kind);
            h.set_mode(if *kind == tar::EntryType::Directory {
                0o755
            } else {
                0o644
            });
            h.set_mtime(1_600_000_000);
            let body: &[u8] = if *kind == tar::EntryType::Regular {
                data
            } else {
                b""
            };
            if matches!(*kind, tar::EntryType::Symlink | tar::EntryType::Link) {
                h.as_old_mut().linkname[..data.len()].copy_from_slice(data);
            }
            if name.len() > 99 {
                // GNU long name
                let mut l = tar::Header::new_gnu();
                l.set_entry_type(tar::EntryType::GNULongName);
                l.set_size(name.len() as u64 + 1);
                l.as_old_mut().name[..13].copy_from_slice(b"././@LongLink");
                l.set_cksum();
                out.extend_from_slice(l.as_bytes());
                let mut n = name.to_vec();
                n.push(0);
                n.resize(n.len().div_ceil(512) * 512, 0);
                out.extend_from_slice(&n);
                h.as_old_mut().name[..99].copy_from_slice(&name[..99]);
            } else {
                h.as_old_mut().name[..name.len()].copy_from_slice(name);
            }
            h.set_size(body.len() as u64);
            h.set_cksum();
            out.extend_from_slice(h.as_bytes());
            let mut b = body.to_vec();
            b.resize(b.len().div_ceil(512) * 512, 0);
            out.extend_from_slice(&b);
        }
        out.extend_from_slice(&[0; 1024]);
        out
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    use tar::EntryType as T;

    #[test]
    fn windows_names_that_mean_another_item_are_refused() {
        for ok in [
            "a",
            "한글é.txt",
            "a b",
            ".hidden",
            "cond",
            "COM0",
            "LPT10",
            "x.CON",
        ] {
            assert!(windows_part_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "a.",
            "a ",
            "a:b",
            "a\\b",
            "a*",
            "a?",
            "a|b",
            "a\"b",
            "a<b",
            "a\u{1}",
            "CON",
            "con",
            "Con.txt",
            "nul.tar.gz",
            "AUX",
            "PRN",
            "COM1",
            "lpt9.x",
            "COM¹",
            "CONIN$",
            "con .txt",
        ] {
            assert!(!windows_part_ok(bad), "{bad:?}");
        }
        assert_eq!(stage_path(b"./"), Ok(None));
        assert_eq!(stage_path(b"."), Ok(None));
        let p = stage_path(b"./a//b/./c").unwrap().unwrap();
        assert_eq!(p, Path::new("a").join("b").join("c"));
        assert_eq!(
            stage_path(b"/abs/x").unwrap().unwrap(),
            Path::new("abs").join("x")
        );
        for bad in [
            &b"../x"[..],
            b"a/../../x",
            b"a/b:c",
            b"C:/x",
            b"a\\b",
            b"\xff",
        ] {
            assert!(stage_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn names_are_kept_as_they_were_sent() {
        let t = tempfile::tempdir().unwrap();
        let nfd = "\u{1112}\u{1161}\u{11ab}e\u{301}.txt";
        let long = format!("d/{}", "x".repeat(150));
        let a = archive(&[
            (b"./", T::Directory, b""),
            (b"./d/", T::Directory, b""),
            (format!("./{nfd}").as_bytes(), T::Regular, b"nfd"),
            (long.as_bytes(), T::Regular, b"long"),
        ]);
        unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(names(t.path()), ["d", nfd], "not composed");
        assert_eq!(fs::read(t.path().join(nfd)).unwrap(), b"nfd");
        assert_eq!(fs::read(t.path().join(&long)).unwrap(), b"long");
        let m = fs::metadata(t.path().join(nfd))
            .unwrap()
            .modified()
            .unwrap();
        let secs = m.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs, 1_600_000_000, "time kept");
    }

    #[test]
    fn a_hostile_stream_writes_nothing_outside() {
        let base = tempfile::tempdir().unwrap();
        let dst = base.path().join("stage");
        fs::create_dir(&dst).unwrap();
        let outside = base.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let out_s = outside.to_str().unwrap().as_bytes();
        let cases: Vec<Vec<u8>> = vec![
            archive(&[(b"../evil", T::Regular, b"x")]),
            archive(&[(b"a/../../evil", T::Regular, b"x")]),
            archive(&[(b"a:stream", T::Regular, b"x")]),
            archive(&[(b"CON", T::Regular, b"x")]),
            archive(&[(b"dot.", T::Regular, b"x")]),
            archive(&[(b"back\\slash", T::Regular, b"x")]),
            archive(&[(b"fifo", T::Fifo, b"")]),
            // a link out, then a write through it
            archive(&[(b"ln", T::Symlink, out_s), (b"ln/evil", T::Regular, b"x")]),
            archive(&[(b"ln", T::Symlink, b".."), (b"ln/evil", T::Regular, b"x")]),
            // a hard link to something outside
            archive(&[(b"hl", T::Link, b"../outside/x")]),
        ];
        for (i, a) in cases.iter().enumerate() {
            let r = unpack(&a[..], &dst, &AtomicBool::new(false));
            assert!(r.is_err(), "case {i}: {r:?}");
            assert!(names(&outside).is_empty(), "case {i}");
            assert!(!base.path().join("evil").exists(), "case {i}");
        }
    }

    #[test]
    fn links_inside_and_hard_links_are_kept() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"f", T::Regular, b"data"),
            (b"h", T::Link, b"f"),
            (b"s", T::Symlink, b"f"),
        ]);
        match unpack(&a[..], t.path(), &AtomicBool::new(false)) {
            Ok(()) => {}
            // Windows without the right to make symlinks
            Err(e) if cfg!(windows) && e.contains("1314") => return,
            Err(e) => panic!("{e}"),
        }
        assert_eq!(fs::read(t.path().join("h")).unwrap(), b"data");
        let l = fs::read_link(t.path().join("s")).unwrap();
        assert_eq!(l, Path::new("f"));
    }

    #[test]
    fn esc_stops_it_and_a_short_stream_fails() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[(b"f", T::Regular, b"data")]);
        let r = unpack(&a[..], t.path(), &AtomicBool::new(true));
        assert_eq!(r, Err(crate::i18n::t("취소됨", "Cancelled").to_string()));
        assert!(names(t.path()).is_empty());
        let r = unpack(&a[..600], t.path(), &AtomicBool::new(false));
        assert!(r.is_err(), "{r:?}");
    }
}
