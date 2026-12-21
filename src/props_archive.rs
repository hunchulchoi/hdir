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
    /// The entry list was cut at [`STATS_ENTRIES`].
    pub truncated: bool,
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
    // folders are walked with a stack, not recursion: a path can be deep
    let mut stack: Vec<Vec<String>> = vec![Vec::new()];
    while let Some(dir) = stack.pop() {
        let Some(children) = index.children(&dir) else {
            continue;
        };
        for (name, node) in children {
            match node.kind {
                NodeKind::Dir => {
                    s.folders += 1;
                    let mut sub = dir.clone();
                    sub.push(name.clone());
                    stack.push(sub);
                }
                NodeKind::Link => s.links += 1,
                NodeKind::File => {
                    s.files += 1;
                    s.total = s.total.saturating_add(node.size);
                    if s.largest.as_ref().is_none_or(|(_, n)| node.size > *n) {
                        let mut path = dir.join("/");
                        if !path.is_empty() {
                            path.push('/');
                        }
                        path.push_str(name);
                        s.largest = Some((path, node.size));
                    }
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
    let packed = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let index = crate::archive_io::read_index(path, kind, cfg!(windows), cap)?;
    Ok(stats_of(&index, packed))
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
}
