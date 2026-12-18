//! Archive browsing (HDIR-152), the pure parts: which file is an archive,
//! whether an entry's path is safe, the folder tree built from a flat list of
//! entries, what a folder shows, and what an extraction would write where.
//! Reading and extracting (zip / tar IO) live in [`crate::archive_io`].

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::panel::{Entry, EntryKind, Sort, sort_entries};

/// Most entries kept from one archive; the rest are left out with a message.
pub const MAX_ENTRIES: usize = 200_000;
/// An entry (or a tar stream) that grows past this many bytes per packed
/// byte is refused as a zip bomb ...
pub const MAX_RATIO: u64 = 1000;
/// ... once it is over this size (small files may pack as well as they like).
pub const RATIO_FLOOR: u64 = 1 << 20;

/// An extraction this big (bytes once written) asks before it starts.
pub const ASK_BYTES: u64 = 1 << 30;

/// The archive formats that can be opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Zip,
    Tar,
    TarGz,
}

/// What a file name says it is, or `None` when it is not an archive.
pub fn kind_of(name: &str) -> Option<Kind> {
    let n = name.to_lowercase();
    let plain = |ext: &str| n.len() > ext.len() && n.ends_with(ext);
    if plain(".zip") {
        Some(Kind::Zip)
    } else if plain(".tar.gz") || plain(".tgz") {
        Some(Kind::TarGz)
    } else if plain(".tar") {
        Some(Kind::Tar)
    } else {
        None
    }
}

/// What an archive entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    Dir,
    File,
    /// A symbolic or hard link: shown, never followed or created.
    Link,
}

/// One entry as the archive lists it, before its path is checked.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEntry {
    pub name: String,
    pub kind: NodeKind,
    pub size: u64,
    pub packed: u64,
    pub mtime: Option<SystemTime>,
    pub mode: u32,
    pub encrypted: bool,
}

/// An item of the tree.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub kind: NodeKind,
    pub size: u64,
    pub packed: u64,
    pub mtime: Option<SystemTime>,
    pub mode: u32,
    pub encrypted: bool,
    /// Position in the archive (None for a folder made up from a path).
    pub ordinal: Option<usize>,
}

impl Node {
    fn made_up_dir() -> Node {
        Node {
            kind: NodeKind::Dir,
            size: 0,
            packed: 0,
            mtime: None,
            mode: 0,
            encrypted: false,
            ordinal: None,
        }
    }
}

/// Why an entry's path is not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsafe {
    Absolute,
    Parent,
    Drive,
    Nul,
    WindowsName,
}

fn is_drive(part: &str) -> bool {
    let mut c = part.chars();
    matches!((c.next(), c.next()), (Some(l), Some(':')) if l.is_ascii_alphabetic())
}

/// The parts of an entry path, or why it is refused. `.` and empty parts
/// are dropped (so `./` is no parts at all). With `windows`, `\` separates
/// parts, a drive letter and names Windows cannot make are refused.
pub fn normalize(raw: &str, windows: bool) -> Result<Vec<String>, Unsafe> {
    if raw.contains('\0') {
        return Err(Unsafe::Nul);
    }
    if raw.starts_with('/') || (windows && raw.starts_with('\\')) {
        return Err(Unsafe::Absolute);
    }
    let sep = |c: char| c == '/' || c == '\\';
    // `..` is refused on every system, whichever slash is next to it
    if raw.split(sep).any(|p| p == "..") {
        return Err(Unsafe::Parent);
    }
    let parts: Vec<&str> = if windows {
        raw.split(sep).collect()
    } else {
        raw.split('/').collect()
    };
    let parts: Vec<String> = parts
        .into_iter()
        .filter(|p| !p.is_empty() && *p != ".")
        .map(String::from)
        .collect();
    if windows {
        if parts.first().is_some_and(|p| is_drive(p)) {
            return Err(Unsafe::Drive);
        }
        if parts.iter().any(|p| !crate::untar::windows_part_ok(p)) {
            return Err(Unsafe::WindowsName);
        }
    }
    Ok(parts)
}

fn join_key(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// The whole entry list of an archive as folders.
#[derive(Debug, Default)]
pub struct Index {
    /// Folder (parts joined by `/`, "" is the top) -> what it holds.
    dirs: HashMap<String, BTreeMap<String, Node>>,
    windows: bool,
    cap: usize,
    /// Entries seen (kept or not).
    pub seen: usize,
    /// Entries left out for an unsafe path.
    pub unsafe_skipped: usize,
    /// More than the cap: the rest was not read.
    pub truncated: bool,
}

impl Index {
    pub fn new(windows: bool) -> Index {
        Self::with_cap(windows, MAX_ENTRIES)
    }

    pub fn with_cap(windows: bool, cap: usize) -> Index {
        let mut dirs = HashMap::new();
        dirs.insert(String::new(), BTreeMap::new());
        Index {
            dirs,
            windows,
            cap,
            ..Index::default()
        }
    }

    /// Put entry number `ordinal` in the tree; false once the cap is hit
    /// (stop reading).
    pub fn add(&mut self, ordinal: usize, raw: &RawEntry) -> bool {
        if self.seen >= self.cap {
            self.truncated = true;
            return false;
        }
        self.seen += 1;
        let Ok(parts) = normalize(&raw.name, self.windows) else {
            self.unsafe_skipped += 1;
            return true;
        };
        let Some((name, parents)) = parts.split_last() else {
            return true;
        };
        let mut key = String::new();
        for p in parents {
            let node = self
                .dirs
                .entry(key.clone())
                .or_default()
                .entry(p.clone())
                .or_insert_with(Node::made_up_dir);
            if node.kind != NodeKind::Dir {
                // a folder with things in it wins over a file of that name
                *node = Node::made_up_dir();
            }
            key = join_key(&key, p);
            self.dirs.entry(key.clone()).or_default();
        }
        let full = join_key(&key, name);
        let node = Node {
            kind: raw.kind,
            size: if raw.kind == NodeKind::Dir {
                0
            } else {
                raw.size
            },
            packed: raw.packed,
            mtime: raw.mtime,
            mode: raw.mode,
            encrypted: raw.encrypted,
            ordinal: Some(ordinal),
        };
        if raw.kind == NodeKind::Dir {
            self.dirs.entry(full).or_default();
            self.dirs.entry(key).or_default().insert(name.clone(), node);
        } else if !self.dirs.contains_key(&full) {
            self.dirs.entry(key).or_default().insert(name.clone(), node);
        }
        true
    }

    /// What folder `inner` holds.
    pub fn children(&self, inner: &[String]) -> Option<&BTreeMap<String, Node>> {
        self.dirs.get(&inner.join("/"))
    }

    pub fn node(&self, inner: &[String], name: &str) -> Option<&Node> {
        self.children(inner)?.get(name)
    }
}

/// The panel rows of folder `inner` (with `..` first, in name order).
pub fn list_entries(index: &Index, inner: &[String], show_hidden: bool) -> Option<Vec<Entry>> {
    let children = index.children(inner)?;
    let mut rows = vec![Entry {
        name: "..".into(),
        os_name: "..".into(),
        kind: EntryKind::Parent,
        size: 0,
        modified: None,
        mode: 0,
        hidden: false,
    }];
    for (name, n) in children {
        let hidden = name.starts_with('.');
        if hidden && !show_hidden {
            continue;
        }
        rows.push(Entry {
            name: name.clone(),
            os_name: OsString::from(name),
            kind: match n.kind {
                NodeKind::Dir => EntryKind::Dir,
                NodeKind::File => EntryKind::File,
                NodeKind::Link => EntryKind::Symlink {
                    target_is_dir: false,
                },
            },
            size: n.size,
            modified: n.mtime,
            mode: n.mode,
            hidden,
        });
    }
    sort_entries(&mut rows, Sort::default());
    Some(rows)
}

/// The folders below the archive file in `cwd` (`/a/x.zip/d/e` is `d`, `e`).
pub fn inner_of(cwd: &Path, archive: &Path) -> Option<Vec<String>> {
    let rest = cwd.strip_prefix(archive).ok()?;
    Some(
        rest.components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect(),
    )
}

/// One thing to write.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanItem {
    pub ordinal: Option<usize>,
    /// Where it goes under the destination folder.
    pub rel: PathBuf,
    pub kind: NodeKind,
    pub size: u64,
    pub packed: u64,
    pub encrypted: bool,
    pub mtime: Option<SystemTime>,
    pub mode: u32,
}

/// What an extraction would do.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Folders before what is in them.
    pub items: Vec<PlanItem>,
    /// Files that will be written.
    pub files: u64,
    /// Their declared bytes.
    pub bytes: u64,
    /// Entries that cannot be written here, with the reason.
    pub refused: Vec<String>,
}

/// The items to write for `names` of folder `inner`, folders recursively.
/// Every `rel` is made of plain names only: it cannot leave the destination.
pub fn plan_extract(index: &Index, inner: &[String], names: &[String], windows: bool) -> Plan {
    let mut plan = Plan::default();
    let top = inner.join("/");
    // (folder key, name, path under the destination); popped in order
    let mut stack: Vec<(String, String, PathBuf)> = names
        .iter()
        .rev()
        .map(|n| (top.clone(), n.clone(), PathBuf::from(n)))
        .collect();
    while let Some((dir, name, rel)) = stack.pop() {
        let Some(node) = index.dirs.get(&dir).and_then(|d| d.get(&name)) else {
            continue;
        };
        if windows && !crate::untar::windows_part_ok(&name) {
            plan.refused.push(crate::tr!(
                "Windows에서 만들 수 없는 이름: {}",
                "Windows cannot make this name: {}",
                rel.display()
            ));
            continue;
        }
        if node.kind == NodeKind::File && !node.encrypted {
            plan.files += 1;
            plan.bytes += node.size;
        }
        plan.items.push(PlanItem {
            ordinal: node.ordinal,
            rel: rel.clone(),
            kind: node.kind,
            size: node.size,
            packed: node.packed,
            encrypted: node.encrypted,
            mtime: node.mtime,
            mode: node.mode,
        });
        if node.kind == NodeKind::Dir {
            let key = join_key(&dir, &name);
            if let Some(children) = index.dirs.get(&key) {
                for child in children.keys().rev() {
                    stack.push((key.clone(), child.clone(), rel.join(child)));
                }
            }
        }
    }
    plan
}

/// Whether `written` bytes from `packed` bytes is a believable ratio.
pub fn ratio_ok(packed: u64, written: u64) -> bool {
    written <= RATIO_FLOOR || written <= packed.max(1).saturating_mul(MAX_RATIO)
}

/// A file name for the temp copy shown in the viewer: the entry's own name
/// when it is a plain one here, else a stand-in (keeping a plain extension,
/// which says how to show it).
pub fn view_name(name: &str, windows: bool) -> String {
    let plain = if windows {
        crate::untar::windows_part_ok(name)
    } else {
        !name.is_empty() && name != ".." && name != "." && !name.contains(['/', '\0'])
    };
    if plain {
        return name.to_string();
    }
    match name.rfind('.') {
        Some(i)
            if i + 1 < name.len()
                && name.len() - i <= 9
                && name[i + 1..].chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            format!("entry{}", &name[i..])
        }
        _ => "entry".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(name: &str, kind: NodeKind, size: u64) -> RawEntry {
        RawEntry {
            name: name.into(),
            kind,
            size,
            packed: size / 2,
            mtime: None,
            mode: 0o644,
            encrypted: false,
        }
    }

    fn file(name: &str, size: u64) -> RawEntry {
        raw(name, NodeKind::File, size)
    }

    fn idx(names: &[&str]) -> Index {
        let mut i = Index::new(false);
        for (n, name) in names.iter().enumerate() {
            let kind = if name.ends_with('/') {
                NodeKind::Dir
            } else {
                NodeKind::File
            };
            i.add(n, &raw(name, kind, 10));
        }
        i
    }

    fn names(i: &Index, inner: &[&str]) -> Vec<String> {
        let inner: Vec<String> = inner.iter().map(|s| s.to_string()).collect();
        list_entries(i, &inner, true)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect()
    }

    #[test]
    fn kind_by_name() {
        assert_eq!(kind_of("a.zip"), Some(Kind::Zip));
        assert_eq!(kind_of("A.ZIP"), Some(Kind::Zip));
        assert_eq!(kind_of("a.tar"), Some(Kind::Tar));
        assert_eq!(kind_of("a.tar.gz"), Some(Kind::TarGz));
        assert_eq!(kind_of("a.tgz"), Some(Kind::TarGz));
        assert_eq!(kind_of("한글 문서.zip"), Some(Kind::Zip));
        assert_eq!(kind_of("a.gz"), None);
        assert_eq!(kind_of("zip"), None);
        assert_eq!(kind_of(".zip"), None);
        assert_eq!(kind_of("a.zip.txt"), None);
    }

    #[test]
    fn normalize_plain_and_dropped_parts() {
        assert_eq!(
            normalize("a/b/c.txt", false),
            Ok(vec!["a".into(), "b".into(), "c.txt".into()])
        );
        assert_eq!(
            normalize("./a//b/./", false),
            Ok(vec!["a".into(), "b".into()])
        );
        assert_eq!(normalize("", false), Ok(vec![]));
        assert_eq!(normalize(".", false), Ok(vec![]));
        assert_eq!(normalize("./", true), Ok(vec![]));
        assert_eq!(
            normalize("한글 폴더/it's \"q\"\n.txt", false)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn normalize_refuses_parent_and_absolute() {
        assert_eq!(normalize("../x", false), Err(Unsafe::Parent));
        assert_eq!(normalize("a/../../x", false), Err(Unsafe::Parent));
        assert_eq!(normalize("a/..", false), Err(Unsafe::Parent));
        assert_eq!(normalize("..\\x", false), Err(Unsafe::Parent));
        assert_eq!(normalize("/etc/passwd", false), Err(Unsafe::Absolute));
        assert_eq!(normalize("/etc/passwd", true), Err(Unsafe::Absolute));
        assert_eq!(normalize("\\share\\x", true), Err(Unsafe::Absolute));
        assert_eq!(normalize("a\0b", false), Err(Unsafe::Nul));
    }

    #[test]
    fn normalize_windows_rules() {
        assert_eq!(normalize("C:/x", true), Err(Unsafe::Drive));
        assert_eq!(normalize("c:x", true), Err(Unsafe::Drive));
        assert_eq!(normalize("a/b:c", true), Err(Unsafe::WindowsName));
        assert_eq!(normalize("a/CON", true), Err(Unsafe::WindowsName));
        assert_eq!(normalize("a/x*.txt", true), Err(Unsafe::WindowsName));
        assert_eq!(normalize("a/x.", true), Err(Unsafe::WindowsName));
        // `\` separates on Windows only
        assert_eq!(normalize("a\\b", true), Ok(vec!["a".into(), "b".into()]));
        assert_eq!(normalize("a\\b", false), Ok(vec!["a\\b".into()]));
        // other systems keep such names
        assert_eq!(normalize("c:x", false), Ok(vec!["c:x".into()]));
        assert_eq!(
            normalize("a/b:c", false),
            Ok(vec!["a".into(), "b:c".into()])
        );
    }

    #[test]
    fn folders_are_made_up_from_paths() {
        let i = idx(&["a/b/c.txt", "a/d.txt", "top.txt"]);
        assert_eq!(names(&i, &[]), vec!["..", "a", "top.txt"]);
        assert_eq!(names(&i, &["a"]), vec!["..", "b", "d.txt"]);
        assert_eq!(names(&i, &["a", "b"]), vec!["..", "c.txt"]);
        let a = i.node(&[], "a").unwrap();
        assert_eq!(a.kind, NodeKind::Dir);
        assert_eq!(a.ordinal, None);
        assert!(list_entries(&i, &["nope".to_string()], true).is_none());
    }

    #[test]
    fn explicit_folder_entries_and_empty_folders() {
        let i = idx(&["empty/", "x/", "x/f"]);
        assert_eq!(names(&i, &[]), vec!["..", "empty", "x"]);
        assert_eq!(names(&i, &["empty"]), vec![".."]);
        assert_eq!(i.node(&[], "empty").unwrap().ordinal, Some(0));
        assert_eq!(i.node(&["x".to_string()], "f").unwrap().ordinal, Some(2));
    }

    #[test]
    fn rows_have_kinds_sizes_and_hidden_flags() {
        let mut i = Index::new(false);
        i.add(0, &file(".hidden", 5));
        i.add(1, &file("shown.txt", 7));
        i.add(2, &raw("link", NodeKind::Link, 0));
        i.add(3, &file("d/f", 1));
        let all = list_entries(&i, &[], true).unwrap();
        let by = |n: &str| all.iter().find(|e| e.name == n).unwrap().clone();
        assert_eq!(by("..").kind, crate::panel::EntryKind::Parent);
        assert_eq!(by("d").kind, crate::panel::EntryKind::Dir);
        assert_eq!(by("shown.txt").size, 7);
        assert!(by(".hidden").hidden);
        assert_eq!(
            by("link").kind,
            crate::panel::EntryKind::Symlink {
                target_is_dir: false
            }
        );
        let shown: Vec<_> = list_entries(&i, &[], false)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(!shown.contains(&".hidden".to_string()));
        assert!(shown.contains(&"shown.txt".to_string()));
    }

    #[test]
    fn later_entry_replaces_earlier_and_folder_beats_file() {
        let mut i = Index::new(false);
        i.add(0, &file("a", 1));
        i.add(1, &file("a", 2));
        assert_eq!(i.node(&[], "a").unwrap().size, 2);
        assert_eq!(i.node(&[], "a").unwrap().ordinal, Some(1));
        // a file named like a folder that has entries: the folder stays
        i.add(2, &file("d/x", 1));
        i.add(3, &file("d", 9));
        assert_eq!(i.node(&[], "d").unwrap().kind, NodeKind::Dir);
        // a folder entry over an earlier file of that name makes it a folder
        i.add(4, &file("e", 1));
        i.add(5, &file("e/y", 1));
        assert_eq!(i.node(&[], "e").unwrap().kind, NodeKind::Dir);
        assert_eq!(names(&i, &["e"]), vec!["..", "y"]);
    }

    #[test]
    fn unsafe_entries_are_left_out_and_counted() {
        let mut i = Index::new(false);
        i.add(0, &file("../evil", 1));
        i.add(1, &file("/abs", 1));
        i.add(2, &file("ok", 1));
        i.add(3, &file("./", 0));
        assert_eq!(names(&i, &[]), vec!["..", "ok"]);
        assert_eq!(i.unsafe_skipped, 2);
        assert_eq!(i.seen, 4);
    }

    #[test]
    fn the_cap_stops_the_listing() {
        let mut i = Index::with_cap(false, 2);
        assert!(i.add(0, &file("a", 1)));
        assert!(i.add(1, &file("b", 1)));
        assert!(!i.add(2, &file("c", 1)));
        assert!(i.truncated);
        assert_eq!(names(&i, &[]), vec!["..", "a", "b"]);
    }

    #[test]
    fn inner_path_below_the_archive_file() {
        let a = Path::new("/x/y/한글 a.zip");
        assert_eq!(inner_of(a, a), Some(vec![]));
        assert_eq!(
            inner_of(&a.join("d").join("e f"), a),
            Some(vec!["d".to_string(), "e f".to_string()])
        );
        assert_eq!(inner_of(Path::new("/x/y"), a), None);
        assert_eq!(inner_of(Path::new("/x/y/한글 a.zip2/d"), a), None);
    }

    #[test]
    fn plan_for_a_file_and_a_folder() {
        let i = idx(&["a/b/c.txt", "a/d.txt", "a/e/", "top.txt", "other/z"]);
        let p = plan_extract(&i, &[], &["a".into(), "top.txt".into()], false);
        let rels: Vec<_> = p.items.iter().map(|x| x.rel.clone()).collect();
        let want: Vec<PathBuf> = ["a", "a/b", "a/b/c.txt", "a/d.txt", "a/e", "top.txt"]
            .iter()
            .map(PathBuf::from)
            .collect();
        assert_eq!(rels, want);
        assert_eq!(p.files, 3);
        assert_eq!(p.bytes, 30);
        assert!(p.refused.is_empty());
        let q = plan_extract(&i, &["a".to_string()], &["d.txt".into()], false);
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].rel, PathBuf::from("d.txt"));
        assert_eq!(q.items[0].ordinal, Some(1));
    }

    #[test]
    fn plan_never_leaves_the_destination() {
        let mut i = Index::new(false);
        // refused when added, so they cannot be planned either
        i.add(0, &file("../x", 1));
        i.add(1, &file("a/../../y", 1));
        i.add(2, &file("ok/f", 1));
        let p = plan_extract(&i, &[], &["ok".into(), "..".into(), "x".into()], false);
        for it in &p.items {
            assert!(
                it.rel
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_))),
                "{:?}",
                it.rel
            );
        }
        assert_eq!(p.items.len(), 2);
    }

    #[test]
    fn plan_refuses_names_windows_cannot_make() {
        let mut i = Index::new(false);
        i.add(0, &file("d/a:b", 1));
        i.add(1, &file("d/fine", 1));
        let p = plan_extract(&i, &[], &["d".into()], true);
        assert_eq!(p.items.len(), 2); // d, d/fine
        assert_eq!(p.refused.len(), 1);
        assert!(p.refused[0].contains("a:b"));
    }

    #[test]
    fn ratio_limit() {
        assert!(ratio_ok(0, 0));
        assert!(ratio_ok(1, RATIO_FLOOR));
        assert!(!ratio_ok(1, RATIO_FLOOR + 1000 * 2));
        assert!(ratio_ok(10_000, 10_000_000));
        assert!(!ratio_ok(10_000, 10_000_001 + RATIO_FLOOR));
        assert!(ratio_ok(5, 5));
    }

    #[test]
    fn view_names_stay_plain() {
        assert_eq!(view_name("a.md", false), "a.md");
        assert_eq!(view_name("한글 파일.txt", true), "한글 파일.txt");
        assert_eq!(view_name("a:b.txt", true), "entry.txt");
        assert_eq!(view_name("CON", true), "entry");
        assert_eq!(view_name("a:b.txt", false), "a:b.txt");
        assert_eq!(view_name("..", false), "entry");
        assert_eq!(view_name("", false), "entry");
    }
}
