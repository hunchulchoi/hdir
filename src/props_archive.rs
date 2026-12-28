//! Statistics of an archive file for the properties popup: how many
//! entries, how big they are unpacked, how well they packed and which one is
//! the largest. Reads the entry list with the archive module (blocking: run
//! it on a worker) and stops at [`STATS_ENTRIES`].

use std::path::Path;

use crate::archive::{Index, Kind, NodeKind};

/// Entries read at most; a longer archive is counted up to here.
pub const STATS_ENTRIES: usize = 50_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub files: usize,
    pub folders: usize,
    pub links: usize,
    /// Bytes of all files unpacked.
    pub total: u64,
    /// Bytes the archive file takes.
    pub packed: u64,
    /// The largest file: its path in the archive and its size.
    pub largest: Option<(String, u64)>,
    /// The entry list was cut at [`STATS_ENTRIES`] or the unpacked-bytes cap.
    pub truncated: bool,
    /// The format compresses (zip, gzip): only then are the packed size and
    /// the ratio worth showing. A plain tar is as big as what it holds.
    pub compressed: bool,
}

/// Unpacked bytes read at most from one tar stream for the popup.
pub const STATS_STREAM_BYTES: u64 = 1 << 30;
/// Largest zip central directory parsed for the popup (64 MiB).
pub const STATS_ZIP_DIR_BYTES: u64 = 64 << 20;

/// The size of the central directory of a zip, from its end record (or the
/// zip64 one): reads only the last bytes. A zip64 sign that cannot be
/// followed is `u64::MAX` (refused).
pub fn cd_size<R: std::io::Read + std::io::Seek>(r: &mut R) -> Option<u64> {
    crate::archive_io::zip_eocd_info(r).map(|(_, size)| size)
}

/// The format of the archive at `path` by its name, if it is one we read.
pub fn kind_of(path: &Path) -> Option<Kind> {
    crate::archive::kind_of(&path.file_name()?.to_string_lossy())
}

/// The numbers of an entry list; `packed` is the archive file's size.
pub fn stats_of(index: &Index, packed: u64) -> Stats {
    let mut s = Stats {
        packed,
        truncated: index.truncated,
        ..Stats::default()
    };
    // folders are walked with a stack of iterators and one shared path, not
    // recursion (a path can be deep) and not a copy of the path per folder
    let mut path: Vec<String> = Vec::new();
    let mut stack = Vec::new();
    if let Some(top) = index.children(&path) {
        stack.push(top.iter());
    }
    while let Some(it) = stack.last_mut() {
        let Some((name, node)) = it.next() else {
            stack.pop();
            path.pop();
            continue;
        };
        match node.kind {
            NodeKind::Dir => {
                s.folders += 1;
                path.push(name.clone());
                match index.children(&path) {
                    Some(sub) => stack.push(sub.iter()),
                    None => {
                        path.pop();
                    }
                }
            }
            NodeKind::Link => s.links += 1,
            NodeKind::File => {
                s.files += 1;
                s.total = s.total.saturating_add(node.size);
                if s.largest.as_ref().is_none_or(|(_, n)| node.size > *n) {
                    let mut full = path.join("/");
                    if !full.is_empty() {
                        full.push('/');
                    }
                    full.push_str(name);
                    s.largest = Some((full, node.size));
                }
            }
        }
    }
    s
}

/// Read the archive at `path` (of `kind`).
pub fn stats(path: &Path, kind: Kind) -> Result<Stats, String> {
    stats_capped(path, kind, STATS_ENTRIES)
}

/// [`stats`] reading at most `cap` entries.
pub fn stats_capped(path: &Path, kind: Kind, cap: usize) -> Result<Stats, String> {
    stats_limited(path, kind, cap, STATS_STREAM_BYTES)
}

/// [`stats_capped`] with a cap on the unpacked bytes of a tar stream too.
pub fn stats_limited(
    path: &Path,
    kind: Kind,
    cap: usize,
    stream_cap: u64,
) -> Result<Stats, String> {
    let packed = crate::archive_io::packed_len(path, kind)?;
    if kind == Kind::Zip {
        // the whole central directory is parsed: look at its size first
        let mut f = crate::archive_io::open_regular(path)?;
        if cd_size(&mut f).is_some_and(|n| n > STATS_ZIP_DIR_BYTES) {
            return Err(crate::tr!(
                "zip의 중앙 디렉터리가 너무 큼",
                "The zip's central directory is too big"
            ));
        }
    }
    let index =
        crate::archive_io::read_index_limits(path, kind, cfg!(windows), cap, Some(stream_cap))?;
    Ok(Stats {
        compressed: kind != Kind::Tar,
        ..stats_of(&index, packed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (n, data) in files {
            if let Some(d) = n.strip_suffix('/') {
                w.add_directory(d, o).unwrap();
            } else {
                w.start_file(*n, o).unwrap();
                w.write_all(data).unwrap();
            }
        }
        w.finish().unwrap();
    }

    fn tar_gz(path: &Path, files: &[(&str, &[u8])], gz: bool) {
        let file = std::fs::File::create(path).unwrap();
        let out: Box<dyn Write> = if gz {
            Box::new(flate2::write::GzEncoder::new(
                file,
                flate2::Compression::default(),
            ))
        } else {
            Box::new(file)
        };
        let mut b = tar::Builder::new(out);
        for (n, data) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, n, *data).unwrap();
        }
        b.into_inner().unwrap().flush().unwrap();
    }

    #[test]
    fn a_zip_reports_counts_sizes_ratio_and_the_largest_entry() {
        let t = tempfile::tempdir().unwrap();
        let z = t.path().join("a b '한글'.zip");
        let big = vec![b'a'; 10_000];
        zip(
            &z,
            &[
                ("docs/", b""),
                ("docs/small.txt", b"12345"),
                ("docs/큰 파일.bin", &big),
                ("top.txt", b"abc"),
            ],
        );
        let s = stats(&z, Kind::Zip).unwrap();
        assert_eq!(s.files, 3);
        assert_eq!(s.folders, 1);
        assert_eq!(s.links, 0);
        assert_eq!(s.total, 5 + 10_000 + 3);
        assert_eq!(s.packed, std::fs::metadata(&z).unwrap().len());
        assert_eq!(s.largest, Some(("docs/큰 파일.bin".to_string(), 10_000)));
        assert!(!s.truncated);
    }

    #[test]
    fn tar_and_tar_gz_report_the_same_entries() {
        let t = tempfile::tempdir().unwrap();
        let data = vec![b'z'; 4096];
        let files: [(&str, &[u8]); 2] = [("x/one", b"1"), ("x/two", &data)];
        for (name, gz) in [("p.tar", false), ("p.tar.gz", true)] {
            let p = t.path().join(name);
            tar_gz(&p, &files, gz);
            let kind = kind_of(&p).unwrap();
            let s = stats(&p, kind).unwrap();
            assert_eq!(s.files, 2, "{name}");
            assert_eq!(s.folders, 1, "{name}: x/ is made up from the paths");
            assert_eq!(s.total, 4097, "{name}");
            assert_eq!(s.largest, Some(("x/two".to_string(), 4096)), "{name}");
            assert_eq!(s.packed, std::fs::metadata(&p).unwrap().len());
        }
        let gz = std::fs::metadata(t.path().join("p.tar.gz")).unwrap().len();
        let plain = std::fs::metadata(t.path().join("p.tar")).unwrap().len();
        assert!(gz < plain, "the gzip one packed better");
    }

    #[test]
    fn a_long_list_is_cut_and_says_so() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("many.tar");
        let names: Vec<String> = (0..20).map(|i| format!("f{i}")).collect();
        let files: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
        tar_gz(&p, &files, false);
        let s = stats_capped(&p, Kind::Tar, 5).unwrap();
        assert!(s.truncated);
        assert!(s.files <= 5);
    }

    #[test]
    fn a_broken_archive_is_an_error() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("bad.zip");
        std::fs::write(&p, b"not a zip").unwrap();
        assert!(stats(&p, Kind::Zip).is_err());
        assert!(stats(&t.path().join("none.zip"), Kind::Zip).is_err());
    }

    /// An end-of-central-directory record with a central directory of `size`.
    fn eocd(size: u32) -> Vec<u8> {
        let mut b = vec![0u8; 5]; // junk before it
        b.extend([0x50, 0x4b, 0x05, 0x06]);
        b.extend([0u8; 8]); // disk numbers, entry counts
        b.extend(size.to_le_bytes());
        b.extend([0u8; 6]); // offset, comment length
        b
    }

    #[test]
    fn the_central_directory_size_comes_from_the_end_record() {
        let mut c = std::io::Cursor::new(eocd(1234));
        assert_eq!(cd_size(&mut c), Some(1234));
        assert_eq!(
            cd_size(&mut std::io::Cursor::new(b"nothing".to_vec())),
            None
        );
    }

    #[test]
    fn a_zip64_end_record_gives_the_big_size() {
        let mut b = vec![0u8; 10];
        let z64_at = b.len() as u64;
        b.extend([0x50, 0x4b, 0x06, 0x06]);
        b.extend([0u8; 36]); // up to the directory size (offset 40)
        b.extend((3u64 << 30).to_le_bytes());
        b.extend([0u8; 8]);
        b.extend([0x50, 0x4b, 0x06, 0x07, 0, 0, 0, 0]);
        b.extend(z64_at.to_le_bytes());
        b.extend([1, 0, 0, 0]);
        b.extend([0x50, 0x4b, 0x05, 0x06]);
        b.extend([0u8; 8]);
        b.extend(0xffff_ffffu32.to_le_bytes());
        b.extend([0u8; 6]);
        assert_eq!(cd_size(&mut std::io::Cursor::new(b)), Some(3u64 << 30));
    }

    #[test]
    fn a_zip_with_a_huge_central_directory_is_refused_before_it_is_parsed() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("huge.zip");
            std::fs::write(&p, eocd(STATS_ZIP_DIR_BYTES as u32 + 1)).unwrap();
            let e = stats(&p, Kind::Zip).unwrap_err();
            assert!(e.contains("too big"), "{e}");
            // a normal one passes the check (then fails as a zip)
            std::fs::write(&p, eocd(100)).unwrap();
            // (an empty zip: fine)
            assert!(stats(&p, Kind::Zip).is_ok());
        });
    }

    #[test]
    fn a_fake_end_record_in_the_comment_cannot_hide_a_huge_directory() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut fake = eocd(10);
            let n = fake.len();
            fake[n - 2..].copy_from_slice(&0xffffu16.to_le_bytes());
            let mut real = vec![0x50, 0x4b, 0x05, 0x06];
            real.extend([0u8; 8]);
            real.extend((STATS_ZIP_DIR_BYTES as u32 + 1).to_le_bytes());
            real.extend([0u8; 4]);
            let comment = [b"x".repeat(8), fake[5..].to_vec()].concat();
            real.extend((comment.len() as u16).to_le_bytes());
            real.extend(comment);
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("sneaky.zip");
            std::fs::write(&p, &real).unwrap();
            assert_eq!(
                cd_size(&mut std::fs::File::open(&p).unwrap()),
                Some(STATS_ZIP_DIR_BYTES + 1)
            );
            let e = stats(&p, Kind::Zip).unwrap_err();
            assert!(e.contains("too big"), "{e}");
        });
    }

    #[test]
    fn an_unreadable_zip64_record_is_refused_too() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("z64.zip");
            std::fs::write(&p, eocd(u32::MAX)).unwrap();
            let e = stats(&p, Kind::Zip).unwrap_err();
            assert!(e.contains("too big"), "{e}");
        });
    }

    #[test]
    fn only_compressed_formats_are_marked_compressed() {
        let t = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            t.path().join("a.zip"),
            t.path().join("a.tar.gz"),
            t.path().join("a.tar"),
        );
        zip(&a, &[("x", b"1")]);
        tar_gz(&b, &[("x", b"1")], true);
        tar_gz(&c, &[("x", b"1")], false);
        assert!(stats(&a, Kind::Zip).unwrap().compressed);
        assert!(stats(&b, Kind::TarGz).unwrap().compressed);
        assert!(!stats(&c, Kind::Tar).unwrap().compressed);
    }

    #[test]
    fn a_stream_that_unpacks_past_the_cap_is_cut_not_read_to_the_end() {
        let t = tempfile::tempdir().unwrap();
        let zeros = vec![0u8; 1 << 20];
        let first: [(&str, &[u8]); 2] = [("a", b"1"), ("zeros", &zeros)];
        for (name, gz) in [("z.tar.gz", true), ("z.tar", false)] {
            let p = t.path().join(name);
            tar_gz(&p, &first, gz);
            let kind = kind_of(&p).unwrap();
            let s = stats_limited(&p, kind, STATS_ENTRIES, 64 * 1024).unwrap();
            assert!(s.truncated, "{name}");
            // with room it reads all
            let all = stats_limited(&p, kind, STATS_ENTRIES, 1 << 30).unwrap();
            assert!(!all.truncated, "{name}");
            assert_eq!(all.total, 1 + (1 << 20), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_in_the_place_of_an_archive_does_not_block_the_worker() {
        let t = tempfile::tempdir().unwrap();
        for (name, kind) in [
            ("f.zip", Kind::Zip),
            ("f.tar", Kind::Tar),
            ("f.tar.gz", Kind::TarGz),
        ] {
            let p = t.path().join(name);
            let c = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()))
                .unwrap();
            // SAFETY: a valid path string.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            let (tx, rx) = std::sync::mpsc::channel();
            let q = p.clone();
            std::thread::spawn(move || {
                let _ = tx.send(stats(&q, kind));
            });
            let got = rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap_or_else(|_| {
                    // free the stuck opener so the thread ends
                    let _ = std::fs::OpenOptions::new().write(true).open(&p);
                    panic!("{name}: blocked on a fifo")
                });
            assert!(got.is_err(), "{name}");
        }
    }

    #[test]
    fn a_deep_folder_chain_is_counted_without_recursion() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("deep.tar");
        let name = format!("{}f.txt", "d/".repeat(200));
        tar_gz(&p, &[(&name, b"12345")], false);
        let s = stats(&p, Kind::Tar).unwrap();
        assert_eq!((s.files, s.folders, s.total), (1, 200, 5));
        assert_eq!(s.largest.unwrap().0, name);
    }

    #[test]
    fn kind_comes_from_the_name() {
        assert_eq!(kind_of(Path::new("/x/a.ZIP")), Some(Kind::Zip));
        assert_eq!(kind_of(Path::new("/x/a.tgz")), Some(Kind::TarGz));
        assert_eq!(kind_of(Path::new("/x/a.txt")), None);
    }

    #[test]
    fn an_empty_archive_has_no_largest_entry() {
        let s = stats_of(&Index::new(false), 22);
        assert_eq!(
            s,
            Stats {
                packed: 22,
                ..Stats::default()
            }
        );
    }

    #[test]
    fn link_entries_are_counted_apart_and_add_no_size() {
        let mut idx = Index::new(false);
        let raw = |name: &str, kind, size| crate::archive::RawEntry {
            name: name.into(),
            kind,
            size,
            packed: 0,
            mtime: None,
            mode: 0o644,
            encrypted: false,
        };
        idx.add(0, &raw("l", NodeKind::Link, 0));
        idx.add(1, &raw("f", NodeKind::File, 7));
        let s = stats_of(&idx, 100);
        assert_eq!((s.files, s.links, s.total), (1, 1, 7));
    }

    #[test]
    fn the_numbers_of_a_7z_and_an_egg() {
        for (name, kind, files, folders, links) in [
            ("solid.7z", Kind::SevenZ, 4, 1, 1),
            ("plain.egg", Kind::Egg, 4, 1, 0),
        ] {
            let p = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/archives")
                .join(name);
            assert_eq!(kind_of(&p), Some(kind));
            let s = stats(&p, kind).unwrap();
            assert_eq!(
                (s.files, s.folders, s.links),
                (files, folders, links),
                "{name}"
            );
            assert!(s.compressed);
            assert_eq!(s.packed, std::fs::metadata(&p).unwrap().len());
        }
    }
}
