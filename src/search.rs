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
        // only a regular file is ever opened: a FIFO would block, a device
        // may act on open
        return if ft.is_dir() {
            Kind::Dir { descend: true }
        } else {
            Kind::File {
                readable: ft.is_file(),
            }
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

/// A file's attributes say its content is not on this machine (a cloud
/// placeholder): reading it would download it. Windows attribute bits
/// OFFLINE, RECALL_ON_OPEN and RECALL_ON_DATA_ACCESS.
#[cfg_attr(not(windows), allow(dead_code))] // Windows reads the attributes
pub(crate) fn is_offline(attrs: u32) -> bool {
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x40000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x400000;
    attrs & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(windows)]
pub(crate) fn offline_entry(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    entry
        .metadata()
        .is_ok_and(|m| is_offline(m.file_attributes()))
}

#[cfg(not(windows))]
pub(crate) fn offline_entry(_entry: &std::fs::DirEntry) -> bool {
    false
}

/// The device a folder lives on (None where there is no such thing).
#[cfg(unix)]
pub(crate) fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.dev())
}

#[cfg(not(unix))]
pub(crate) fn device_of(_path: &Path) -> Option<u64> {
    None
}

/// What the walk needs of a directory entry; the `DirEntry` (which keeps
/// the folder's handle open on unix) is dropped as soon as it is read.
struct Item {
    name: String,
    path: PathBuf,
    ft: std::fs::FileType,
    offline: bool,
}

pub(crate) fn is_hidden(entry: &std::fs::DirEntry, name: &str) -> bool {
    name.starts_with('.')
        || (cfg!(windows)
            && entry
                .metadata()
                .is_ok_and(|m| crate::panel::is_hidden(name, &m)))
}

/// The entries of `dir`, sorted by name; None when it cannot be read.
fn list_dir(dir: &Path, show_hidden: bool, sum: &mut Summary) -> Option<Vec<Item>> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        sum.skipped += 1;
        return None;
    };
    let mut list = Vec::new();
    for e in rd {
        let Ok(e) = e else {
            sum.skipped += 1;
            continue;
        };
        let name = e.file_name().to_string_lossy().into_owned();
        if !show_hidden && is_hidden(&e, &name) {
            continue;
        }
        let Ok(ft) = e.file_type() else {
            sum.skipped += 1;
            continue;
        };
        list.push(Item {
            offline: offline_entry(&e),
            path: e.path(),
            name,
            ft,
        });
    }
    list.sort_by(|a, b| a.name.cmp(&b.name));
    Some(list)
}

/// A one-line excerpt of `text` (tabs as spaces) around char column `col`.
fn snippet(text: &str, col: usize) -> String {
    let chars: Vec<char> = text
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect();
    let start = col.min(chars.len()).saturating_sub(SNIPPET / 5);
    let end = (start + SNIPPET).min(chars.len());
    let body: String = chars[start..end].iter().collect();
    let body = body.trim();
    if start > 0 {
        format!("…{body}")
    } else {
        body.to_string()
    }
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
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    // a file swapped for a FIFO since it was listed must not hold the open
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, libc::O_NONBLOCK);
    let Ok(file) = open.open(path) else {
        return Scan::Skipped;
    };
    match file.metadata() {
        Ok(m) if m.len() > MAX_FILE_BYTES => return Scan::Skipped,
        // not a regular file after all: never read it
        Ok(m) if !m.is_file() => return Scan::Miss,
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
        let folded = crate::pattern::fold_text(&text);
        if let Some(at) = folded.find(needle) {
            let col = folded[..at].chars().count();
            return Scan::Hit(line, snippet(&text, col));
        }
    }
}

/// Walk `root` depth first (names sorted in each folder), sending every hit
/// to `sink`. Without text a name match is a hit (files and folders); with
/// text, a file whose name matches and that holds the text. Folders on
/// another device than the root are listed but not entered.
pub fn run(root: &Path, query: &Query, cancel: &AtomicBool, sink: &mut dyn FnMut(Hit)) -> Summary {
    run_with(root, query, cancel, sink, &device_of)
}

/// [`run`] with the device lookup replaceable (tests).
pub fn run_with(
    root: &Path,
    query: &Query,
    cancel: &AtomicBool,
    sink: &mut dyn FnMut(Hit),
    device: &dyn Fn(&Path) -> Option<u64>,
) -> Summary {
    let needle = query
        .text
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(crate::pattern::fold_text);
    let mut sum = Summary::default();
    let root_dev = device(root);
    // each open folder: its path below the root and the entries still to do
    let mut stack: Vec<(PathBuf, std::vec::IntoIter<Item>)> = Vec::new();
    if let Some(list) = list_dir(root, query.show_hidden, &mut sum) {
        stack.push((PathBuf::new(), list.into_iter()));
    }
    while let Some((rel, entries)) = stack.last_mut() {
        if cancel.load(Ordering::Relaxed) {
            sum.cancelled = true;
            return sum;
        }
        let Some(item) = entries.next() else {
            stack.pop();
            continue;
        };
        let rel_path = rel.join(&item.name);
        let (is_dir, mut descend, readable) = match kind_of(&item.ft, &item.path) {
            Kind::Dir { descend } => (true, descend, false),
            Kind::File { readable } => (false, false, readable),
        };
        if descend && root_dev.is_some() && device(&item.path) != root_dev {
            descend = false; // another filesystem (a mount, /proc, a share)
        }
        let mut hit = None;
        match &needle {
            None => {
                if query.name.filters(&item.name, is_dir) {
                    hit = Some(Hit {
                        rel: rel_path.clone(),
                        is_dir,
                        line: None,
                    });
                }
            }
            Some(_) if !is_dir && item.offline && query.name.filters(&item.name, false) => {
                sum.skipped += 1; // reading would download it
            }
            Some(n) if !is_dir && readable && query.name.filters(&item.name, false) => {
                match scan(&item.path, n, cancel) {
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
        if descend && let Some(list) = list_dir(&item.path, query.show_hidden, &mut sum) {
            stack.push((rel_path, list.into_iter()));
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
        fs::write(r.join("it's q.txt"), "needle\n").unwrap();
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
        let (hits, _) = search(t.path(), &q("it's q*", None));
        assert_eq!(rels(&hits), ["it's q.txt"]);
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
        assert_eq!(rels(&hits), ["it's q.txt", "src/b.rs"]);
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

    #[cfg(unix)]
    #[test]
    fn fifos_are_never_opened() {
        let t = tempfile::tempdir().unwrap();
        let fifo = t.path().join("pipe.txt");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        fs::write(t.path().join("z.txt"), "needle").unwrap();
        let root = t.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(search(&root, &q("*", Some("needle"))));
        });
        let (hits, s) = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the search must not block on a FIFO");
        assert_eq!(rels(&hits), ["z.txt"]);
        assert_eq!(s.skipped, 0);
        // by name the FIFO is still listed
        let (hits, _) = search(t.path(), &q("pipe*", None));
        assert_eq!(rels(&hits), ["pipe.txt"]);
    }

    #[test]
    fn deep_trees_do_not_hold_a_directory_handle_per_level() {
        let t = tempfile::tempdir().unwrap();
        let mut p = t.path().to_path_buf();
        let mut made = 0;
        for _ in 0..400 {
            p.push("d");
            if fs::create_dir(&p).is_err() {
                break;
            }
            made += 1;
        }
        assert!(made > 300, "only {made} levels could be made");
        fs::write(p.join("deep.txt"), "needle").unwrap();
        // more levels than the default open-file limit of some systems
        let (hits, s) = search(t.path(), &q("*.txt", Some("needle")));
        assert_eq!(hits.len(), 1, "skipped {}", s.skipped);
        assert_eq!(s.skipped, 0);
    }

    #[test]
    fn offline_attribute_bits() {
        assert!(is_offline(0x400000), "recall on data access");
        assert!(is_offline(0x40000), "recall on open");
        assert!(is_offline(0x1000), "offline");
        assert!(is_offline(0x20 | 0x1000));
        assert!(!is_offline(0x20), "archive");
        assert!(!is_offline(0));
    }

    #[test]
    fn other_filesystems_are_listed_but_not_entered() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("mnt")).unwrap();
        fs::create_dir(t.path().join("home")).unwrap();
        fs::write(t.path().join("mnt/in.txt"), "needle").unwrap();
        fs::write(t.path().join("home/in.txt"), "needle").unwrap();
        let cancel = AtomicBool::new(false);
        let mut hits = Vec::new();
        let dev = |p: &Path| Some(if p.ends_with("mnt") { 2 } else { 1 });
        let s = run_with(
            t.path(),
            &q("*", None),
            &cancel,
            &mut |h| hits.push(h),
            &dev,
        );
        assert_eq!(
            rels(&hits),
            ["home", "home/in.txt", "mnt"],
            "mnt shows but is not searched"
        );
        assert_eq!(s.skipped, 0);
    }

    #[test]
    fn snippets_turn_tabs_to_spaces_and_center_on_the_match() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a.txt"), "\tindented\tneedle\n").unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(hits[0].line.as_ref().unwrap().1, "indented needle");
        let line = format!("{}needle{}", "x".repeat(1000), "y".repeat(1000));
        fs::write(t.path().join("a.txt"), line).unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        let snip = &hits[0].line.as_ref().unwrap().1;
        assert!(snip.contains("needle"), "{snip}");
        assert!(snip.starts_with('…'), "cut at the front: {snip}");
        assert!(snip.chars().count() <= SNIPPET + 1);
    }

    #[test]
    fn a_missing_root_is_one_skipped_folder() {
        let t = tempfile::tempdir().unwrap();
        let (hits, s) = search(&t.path().join("gone"), &q("*", None));
        assert!(hits.is_empty());
        assert_eq!(s.skipped, 1);
    }
}
