//! File search under a folder (Alt+F7): names by pattern, optionally the
//! text inside files. Pure of the app: [`run`] walks a root, checks the
//! cancel flag as it goes and hands every hit to a sink, so it runs on a
//! worker and is tested on temp trees.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::pattern::Matcher;

/// Hits kept at most; the walk stops there.
pub const MAX_RESULTS: usize = 5000;
/// Files larger than this are not read for text (counted as skipped).
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct Query {
    pub name: Matcher,
    /// Text to find inside files (case-blind); `None`: names only.
    pub text: Option<String>,
    pub show_hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// Path below the search root.
    pub rel: PathBuf,
    pub is_dir: bool,
    /// First matching line (1-based) and its trimmed text.
    pub line: Option<(usize, String)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub found: usize,
    /// Stopped at [`MAX_RESULTS`].
    pub capped: bool,
    pub cancelled: bool,
    /// Folders and files that could not be read, and files too big to read.
    pub skipped: usize,
}

/// Longest stretch of a line read at once; a longer line is read in parts
/// (a match across a part boundary is not seen).
const MAX_CHUNK: u64 = 64 * 1024;
/// A file is binary when a NUL shows in its first bytes.
const SNIFF: usize = 8192;
/// Longest snippet kept for a content hit, in chars.
const SNIPPET: usize = 200;

/// What an entry is for the walk.
enum Kind {
    /// `descend`: false for a link to a folder (never followed: no loops).
    Dir { descend: bool },
    /// `readable`: false when the target is gone (a dangling link).
    File { readable: bool },
}

fn kind_of(ft: &std::fs::FileType, path: &Path) -> Kind {
    if !ft.is_symlink() {
        return if ft.is_dir() {
            Kind::Dir { descend: true }
        } else {
            Kind::File { readable: true }
        };
    }
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => Kind::Dir { descend: false },
        Ok(m) => Kind::File {
            readable: m.is_file(),
        },
        Err(_) => Kind::File { readable: false },
    }
}

fn is_hidden(entry: &std::fs::DirEntry, name: &str) -> bool {
    name.starts_with('.')
        || (cfg!(windows)
            && entry
                .metadata()
                .is_ok_and(|m| crate::panel::is_hidden(name, &m)))
}

enum Scan {
    Hit(usize, String),
    Miss,
    /// Could not be read, or is too big to read.
    Skipped,
}

/// The first line of `path` holding `needle` (already folded).
fn scan(path: &Path, needle: &str, cancel: &AtomicBool) -> Scan {
    use std::io::{BufRead, BufReader, Read};
    let Ok(file) = std::fs::File::open(path) else {
        return Scan::Skipped;
    };
    match file.metadata() {
        Ok(m) if m.len() > MAX_FILE_BYTES => return Scan::Skipped,
        Ok(m) if !m.is_file() => return Scan::Miss, // a FIFO would block
        Err(_) => return Scan::Skipped,
        _ => {}
    }
    let mut reader = BufReader::with_capacity(MAX_CHUNK as usize, file);
    match reader.fill_buf() {
        Ok(head) if head[..head.len().min(SNIFF)].contains(&0) => return Scan::Miss,
        Ok(_) => {}
        Err(_) => return Scan::Skipped,
    }
    let (mut line, mut continued) = (0, false);
    let mut chunk = Vec::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Scan::Miss;
        }
        chunk.clear();
        match (&mut reader).take(MAX_CHUNK).read_until(b'\n', &mut chunk) {
            Ok(0) => return Scan::Miss,
            Ok(_) => {}
            Err(_) => return Scan::Skipped,
        }
        if chunk.contains(&0) {
            return Scan::Miss; // binary after all
        }
        if !continued {
            line += 1;
        }
        continued = !chunk.ends_with(b"\n");
        let text = String::from_utf8_lossy(&chunk);
        if crate::pattern::fold_text(&text).contains(needle) {
            let snippet: String = text.trim().chars().take(SNIPPET).collect();
            return Scan::Hit(line, snippet);
        }
    }
}

/// Walk `root` depth first (names sorted in each folder), sending every hit
/// to `sink`. Without text a name match is a hit (files and folders); with
/// text, a file whose name matches and that holds the text.
pub fn run(root: &Path, query: &Query, cancel: &AtomicBool, sink: &mut dyn FnMut(Hit)) -> Summary {
    let needle = query
        .text
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(crate::pattern::fold_text);
    let mut sum = Summary::default();
    // each open folder: its path below the root and its entries still to do
    let mut stack: Vec<(PathBuf, std::vec::IntoIter<(String, std::fs::DirEntry)>)> = Vec::new();
    let open = |rel: PathBuf, sum: &mut Summary| {
        let Ok(rd) = std::fs::read_dir(root.join(&rel)) else {
            sum.skipped += 1;
            return None;
        };
        let mut list: Vec<(String, std::fs::DirEntry)> = Vec::new();
        for e in rd {
            match e {
                Ok(e) => list.push((e.file_name().to_string_lossy().into_owned(), e)),
                Err(_) => sum.skipped += 1,
            }
        }
        list.sort_by(|a, b| a.0.cmp(&b.0));
        Some((rel, list.into_iter()))
    };
    stack.extend(open(PathBuf::new(), &mut sum));
    while let Some((rel, entries)) = stack.last_mut() {
        if cancel.load(Ordering::Relaxed) {
            sum.cancelled = true;
            return sum;
        }
        let Some((name, entry)) = entries.next() else {
            stack.pop();
            continue;
        };
        if !query.show_hidden && is_hidden(&entry, &name) {
            continue;
        }
        let rel_path = rel.join(entry.file_name());
        let Ok(ft) = entry.file_type() else {
            sum.skipped += 1;
            continue;
        };
        let kind = kind_of(&ft, &entry.path());
        let (is_dir, descend, readable) = match kind {
            Kind::Dir { descend } => (true, descend, false),
            Kind::File { readable } => (false, false, readable),
        };
        let mut hit = None;
        match &needle {
            None => {
                if query.name.filters(&name, is_dir) {
                    hit = Some(Hit {
                        rel: rel_path.clone(),
                        is_dir,
                        line: None,
                    });
                }
            }
            Some(n) if !is_dir && readable && query.name.filters(&name, false) => {
                match scan(&entry.path(), n, cancel) {
                    Scan::Hit(line, snippet) => {
                        hit = Some(Hit {
                            rel: rel_path.clone(),
                            is_dir: false,
                            line: Some((line, snippet)),
                        });
                    }
                    Scan::Miss => {}
                    Scan::Skipped => sum.skipped += 1,
                }
            }
            Some(_) => {}
        }
        if cancel.load(Ordering::Relaxed) {
            sum.cancelled = true;
            return sum;
        }
        if let Some(h) = hit {
            if sum.found >= MAX_RESULTS {
                sum.capped = true;
                return sum;
            }
            sum.found += 1;
            sink(h);
        }
        if descend {
            stack.extend(open(rel_path, &mut sum));
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn q(name: &str, text: Option<&str>) -> Query {
        Query {
            name: Matcher::new(name),
            text: text.map(String::from),
            show_hidden: false,
        }
    }

    fn search(root: &Path, query: &Query) -> (Vec<Hit>, Summary) {
        let cancel = AtomicBool::new(false);
        let mut hits = Vec::new();
        let s = run(root, query, &cancel, &mut |h| hits.push(h));
        (hits, s)
    }

    fn rels(hits: &[Hit]) -> Vec<String> {
        hits.iter()
            .map(|h| h.rel.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    fn tree() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("src/deep")).unwrap();
        fs::create_dir_all(r.join("한글 폴더")).unwrap();
        fs::write(r.join("a.rs"), "fn main() {}\n").unwrap();
        fs::write(r.join("src/b.rs"), "// one\n// Needle here\n").unwrap();
        fs::write(r.join("src/deep/c.md"), "no match\n").unwrap();
        fs::write(
            r.join("한글 폴더/내 파일.txt"),
            "첫 줄\n  찾을 글자 있음  \n",
        )
        .unwrap();
        fs::write(r.join("it's \"q\".txt"), "needle\n").unwrap();
        t
    }

    #[test]
    fn name_pattern_finds_files_and_folders_at_any_depth() {
        let t = tree();
        let (hits, s) = search(t.path(), &q("*.rs", None));
        assert_eq!(rels(&hits), ["a.rs", "src/b.rs"]);
        assert_eq!(s.found, 2);
        assert!(!s.capped && !s.cancelled);
        assert!(hits.iter().all(|h| h.line.is_none() && !h.is_dir));
        // a substring pattern also matches a folder name
        let (hits, _) = search(t.path(), &q("deep", None));
        assert_eq!(rels(&hits), ["src/deep"]);
        assert!(hits[0].is_dir);
    }

    #[test]
    fn korean_and_odd_names_are_found() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("내 파일", None));
        assert_eq!(rels(&hits), ["한글 폴더/내 파일.txt"]);
        let (hits, _) = search(t.path(), &q("it's \"q\"*", None));
        assert_eq!(rels(&hits), ["it's \"q\".txt"]);
    }

    #[test]
    fn several_patterns_separated_by_semicolons() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*.md;a.rs", None));
        assert_eq!(rels(&hits), ["a.rs", "src/deep/c.md"]);
    }

    #[test]
    fn content_search_reports_first_line_case_blind_with_trimmed_snippet() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*", Some("NEEDLE")));
        assert_eq!(rels(&hits), ["it's \"q\".txt", "src/b.rs"]);
        assert_eq!(hits[1].line, Some((2, "// Needle here".to_string())));
        assert_eq!(hits[0].line, Some((1, "needle".to_string())));
        let (hits, _) = search(t.path(), &q("*", Some("찾을 글자")));
        assert_eq!(hits[0].line, Some((2, "찾을 글자 있음".to_string())));
    }

    #[test]
    fn content_search_only_looks_in_files_matching_the_name() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*.rs", Some("needle")));
        assert_eq!(rels(&hits), ["src/b.rs"]);
    }

    #[test]
    fn binary_files_are_skipped_for_content() {
        let t = tree();
        let mut data = b"needle".to_vec();
        data.push(0);
        data.extend_from_slice(b"needle");
        fs::write(t.path().join("bin.dat"), data).unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        assert!(!rels(&hits).contains(&"bin.dat".to_string()));
        assert_eq!(s.skipped, 0, "binary is not an error");
    }

    #[test]
    fn long_lines_and_late_matches_are_found() {
        let t = tempfile::tempdir().unwrap();
        let mut body = "x".repeat(200_000);
        body.push('\n');
        body.push_str("second needle\n");
        fs::write(t.path().join("long.txt"), body).unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(hits[0].line.as_ref().unwrap().0, 2, "line numbers hold");
        // a match in the first, very long line has a bounded snippet
        fs::write(
            t.path().join("long.txt"),
            format!("needle{}", "y".repeat(300_000)),
        )
        .unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        let snippet = &hits[0].line.as_ref().unwrap().1;
        assert!(snippet.chars().count() <= 201, "{}", snippet.len());
    }

    #[test]
    fn hidden_entries_follow_show_hidden() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(".git")).unwrap();
        fs::write(t.path().join(".git/cfg"), "needle").unwrap();
        fs::write(t.path().join(".rc"), "needle").unwrap();
        fs::write(t.path().join("vis"), "needle").unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(rels(&hits), ["vis"]);
        let mut query = q("*", Some("needle"));
        query.show_hidden = true;
        let (hits, _) = search(t.path(), &query);
        assert_eq!(rels(&hits), [".git/cfg", ".rc", "vis"]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_folders_are_not_followed() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        fs::write(t.path().join("real/f.txt"), "needle").unwrap();
        std::os::unix::fs::symlink(t.path(), t.path().join("real/loop")).unwrap();
        std::os::unix::fs::symlink(t.path().join("real"), t.path().join("link")).unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(rels(&hits), ["real/f.txt"]);
        assert!(!s.cancelled);
        // by name the link itself is listed, not what is below it
        let (hits, _) = search(t.path(), &q("*", None));
        assert_eq!(rels(&hits), ["link", "real", "real/f.txt", "real/loop"]);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_folders_are_counted_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("locked")).unwrap();
        fs::write(t.path().join("ok.txt"), "needle").unwrap();
        fs::set_permissions(t.path().join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        fs::set_permissions(t.path().join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(rels(&hits), ["ok.txt"]);
        if fs::read_dir(t.path().join("locked")).is_ok() {
            return; // running as root: nothing is locked
        }
        assert_eq!(s.skipped, 1);
    }

    #[test]
    fn results_are_capped() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..(MAX_RESULTS + 20) {
            fs::write(t.path().join(format!("f{i:05}")), "").unwrap();
        }
        let (hits, s) = search(t.path(), &q("*", None));
        assert_eq!(hits.len(), MAX_RESULTS);
        assert_eq!(s.found, MAX_RESULTS);
        assert!(s.capped);
    }

    #[test]
    fn cancel_stops_the_walk() {
        let t = tree();
        let cancel = AtomicBool::new(false);
        let mut n = 0;
        let s = run(t.path(), &q("*", None), &cancel, &mut |_| {
            n += 1;
            cancel.store(true, Ordering::Relaxed);
        });
        assert_eq!(n, 1, "no hit after the flag was set");
        assert!(s.cancelled);
        // set before the start: nothing at all
        let mut n = 0;
        let s = run(t.path(), &q("*", None), &cancel, &mut |_| n += 1);
        assert_eq!((n, s.cancelled), (0, true));
    }

    #[test]
    fn a_missing_root_is_one_skipped_folder() {
        let t = tempfile::tempdir().unwrap();
        let (hits, s) = search(&t.path().join("gone"), &q("*", None));
        assert!(hits.is_empty());
        assert_eq!(s.skipped, 1);
    }
}
