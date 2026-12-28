//! Archive browsing (HDIR-152), the pure parts: which file is an archive,
//! whether an entry's path is safe, the folder tree built from a flat list of
//! entries, what a folder shows, and what an extraction would write where.
//! Reading and extracting (zip / tar IO) live in [`crate::archive_io`].

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use unicode_normalization::UnicodeNormalization;

use crate::panel::{Entry, EntryKind, Sort, sort_entries};

/// Most entries kept from one archive; the rest are left out with a message.
pub const MAX_ENTRIES: usize = 200_000;
/// An entry (or a tar stream) that grows past this many bytes per packed
/// byte is refused as a zip bomb ...
pub const MAX_RATIO: u64 = 1000;
/// The same for 7z and EGG: LZMA packs zeros about 7000 to 1.
pub const MAX_RATIO_LZMA: u64 = 10_000;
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
    SevenZ,
    /// ALZip's format, also split in `.vol1.egg`, `.vol2.egg`, ... Opened and
    /// unpacked only.
    Egg,
}

/// The archive format to create for `name`, or `None` when unsupported.
/// Supports `.zip`, `.tar.gz`, `.tgz` and `.7z`.
pub fn pack_kind_of(name: &str) -> Option<Kind> {
    match kind_of(name) {
        kind @ Some(Kind::Zip | Kind::TarGz | Kind::SevenZ) => kind,
        Some(Kind::Tar | Kind::Egg) | None => None,
    }
}

/// `name` of a volume of a split EGG (`x.vol2.egg`) taken apart: what is
/// before the number, the number's digits, and the ending.
fn volume_parts(name: &str) -> Option<(&str, &str, &str)> {
    let dot = name.len().checked_sub(4)?;
    let ext = name.get(dot..)?;
    if !ext.eq_ignore_ascii_case(".egg") {
        return None;
    }
    let base = &name[..dot];
    let digits = base.len() - base.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (head, number) = base.split_at(base.len() - digits);
    let mark = head.get(head.len().checked_sub(4)?..)?;
    let named = head.len() > 4 && mark.eq_ignore_ascii_case(".vol");
    (named && number.bytes().any(|b| b != b'0')).then_some((head, number, ext))
}

/// Which volume of a split EGG `name` is, counted from 1.
pub fn volume_of(name: &str) -> Option<u32> {
    volume_parts(name)?.1.parse().ok()
}

/// The name of volume `n` of the set the volume `name` is in, spelled (and
/// padded with zeros) as `name` is.
pub fn volume_name(name: &str, n: u32) -> Option<String> {
    let (head, number, ext) = volume_parts(name)?;
    let width = if number.starts_with('0') {
        number.len()
    } else {
        1
    };
    Some(format!("{head}{n:0width$}{ext}"))
}

/// Suggest an archive filename (always ending in `.zip`) for `sources` in `cwd`.
pub fn default_archive_name(sources: &[PathBuf], cwd: &Path) -> String {
    let base = if sources.len() == 1 {
        sources[0]
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("archive")
            .to_string()
    } else {
        cwd.file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("archive")
            .to_string()
    };
    format!("{base}.zip")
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
    } else if plain(".7z") {
        Some(Kind::SevenZ)
    } else if plain(".egg") {
        Some(Kind::Egg)
    } else {
        None
    }
}

/// `paths` with each split set named once, by the first of its volumes
/// among them: it is unpacked whole from any of them.
pub fn one_of_each_set(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let set_of = |p: &Path| {
        let name = p.file_name()?.to_string_lossy();
        Some((volume_name(&name, 1)?, volume_of(&name)?))
    };
    let mut firsts: BTreeMap<PathBuf, u32> = BTreeMap::new();
    for p in &paths {
        if let Some((first, n)) = set_of(p) {
            let least = firsts.entry(p.with_file_name(first)).or_insert(n);
            *least = n.min(*least);
        }
    }
    paths.retain(|p| {
        set_of(p).is_none_or(|(first, n)| firsts.get(&p.with_file_name(first)) == Some(&n))
    });
    paths
}

/// What the folder an archive is unpacked into is called (HDIR-435): its
/// file name without the ending, never one that leads elsewhere.
pub fn unpack_stem(name: &str, windows: bool) -> String {
    let cut = |ext: &str| {
        let at = name.len().checked_sub(ext.len())?;
        let tail = name.get(at..)?;
        tail.eq_ignore_ascii_case(ext).then(|| &name[..at])
    };
    // a volume of a split EGG: the set's name
    let volume = volume_parts(name).map(|(head, _, _)| &head[..head.len() - 4]);
    let mut stem = volume
        .or_else(|| {
            [".tar.gz", ".tgz", ".tar", ".zip", ".7z", ".egg"]
                .into_iter()
                .find_map(cut)
        })
        .unwrap_or(name);
    if windows {
        stem = stem.trim_end_matches(['.', ' ']);
    }
    if matches!(stem, "" | "." | "..") {
        return "archive".into();
    }
    if !windows || crate::untar::windows_part_ok(stem) {
        return stem.into();
    }
    // (a file on a share can have a name Windows itself would not make)
    let refused = |c: char| c < ' ' || r#"<>:"/\|?*"#.contains(c);
    let stem = stem.replace(refused, "_");
    match crate::untar::windows_part_ok(&stem) {
        true => stem,
        // a device
        false => format!("_{stem}"),
    }
}

/// `name` as two names are told apart here: however it was composed, and in
/// either case.
pub fn name_key(name: &str) -> String {
    name.nfc().collect::<String>().to_lowercase()
}

/// `stem`, or `stem (2)`, `stem (3)` ...: the first that is not `taken`.
pub fn free_name(stem: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut name = stem.to_string();
    let mut n = 1u64;
    while taken(&name) {
        n += 1;
        name = format!("{stem} ({n})");
    }
    name
}

/// Resource forks macOS puts in a zip; its unpacker makes no files of them.
pub const MAC_EXTRA: &str = "__MACOSX";

/// Whether `name` is the `._x` that macOS's `tar` writes beside an `x` for
/// its attributes. Its unpacker makes no file of it. One without its `x` is
/// a file like any other.
pub fn is_mac_attributes(name: &str, beside: &BTreeMap<String, Node>) -> bool {
    name.strip_prefix("._")
        .is_some_and(|x| beside.contains_key(x))
}

/// The one folder at the top of the archive, when apart from the macOS
/// extras that is all there is.
pub fn sole_top_folder(index: &Index) -> Option<&str> {
    let children = index.children(&[])?;
    let mut top = children
        .iter()
        .filter(|(n, _)| *n != MAC_EXTRA && !is_mac_attributes(n, children));
    match (top.next(), top.next()) {
        (Some((name, node)), None) if node.kind == NodeKind::Dir => Some(name),
        _ => None,
    }
}

/// What of a whole archive is written into the folder called `dest`: the
/// names of a folder of it. One top folder called as `dest` is not made
/// twice: what is in it is taken, without the macOS extras beside it. So is
/// one called as the archive (`stem`), but only into a folder that is `new`:
/// its files are not strewn among others. Everything else is written as it
/// is. An empty folder is only taken as `dest` itself, so that it is not lost.
pub fn whole_top(index: &Index, dest: &str, stem: &str, new: bool) -> (Vec<String>, Vec<String>) {
    let names = |inner: &[String]| -> Vec<String> {
        index
            .children(inner)
            .map(|c| c.keys().cloned().collect())
            .unwrap_or_default()
    };
    if let Some(folder) = sole_top_folder(index) {
        let same = |other: &str| folder.nfc().eq(other.nfc());
        let inner = vec![folder.to_string()];
        let held = names(&inner);
        if same(dest) || (new && same(stem) && !held.is_empty()) {
            return (inner, held);
        }
    }
    (Vec::new(), names(&[]))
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
    /// For a folder: its number in the [`Index`].
    dir: Option<usize>,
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
            dir: None,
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
    /// More than [`MAX_NAME_BYTES`] bytes or [`MAX_PARTS`] parts.
    TooLong,
}

/// Longest entry path taken, in bytes.
pub const MAX_NAME_BYTES: usize = 4096;
/// Most folders (plus the name) in an entry path taken.
pub const MAX_PARTS: usize = 256;
/// Most tree items (folders and files) kept from one archive.
pub const MAX_NODES: usize = 1_000_000;
/// Most bytes of entry names kept from one archive.
pub const MAX_NAME_BUDGET: usize = 64 << 20;

/// What cut a listing short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cut {
    /// More entries than [`MAX_ENTRIES`].
    Entries,
    /// More tree items than [`MAX_NODES`].
    Nodes,
    /// More name bytes than [`MAX_NAME_BUDGET`].
    Names,
}

fn is_drive(part: &str) -> bool {
    let mut c = part.chars();
    matches!((c.next(), c.next()), (Some(l), Some(':')) if l.is_ascii_alphabetic())
}

/// The parts of an entry path, or why it is refused. `.` and empty parts
/// are dropped (so `./` is no parts at all). With `windows`, `\` separates
/// parts, a drive letter and names Windows cannot make are refused.
pub fn normalize(raw: &str, windows: bool) -> Result<Vec<String>, Unsafe> {
    if raw.len() > MAX_NAME_BYTES {
        return Err(Unsafe::TooLong);
    }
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
    if parts.len() > MAX_PARTS {
        return Err(Unsafe::TooLong);
    }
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

/// The whole entry list of an archive as folders. Folders are numbered (the
/// top is 0) and each holds its items by name, so a path of N parts costs
/// N items, not N prefixes.
#[derive(Debug, Default)]
pub struct Index {
    /// By folder number: what it holds.
    dirs: Vec<BTreeMap<String, Node>>,
    windows: bool,
    cap: usize,
    max_nodes: usize,
    /// Items in the tree.
    nodes: usize,
    /// Entries seen (kept or not).
    pub seen: usize,
    /// Entries left out for an unsafe path.
    pub unsafe_skipped: usize,
    /// More than the cap: the rest was not read.
    pub truncated: bool,
    /// Which limit did it.
    pub cut: Option<Cut>,
    /// An entry that is no folder left no item of its own: a later one of the
    /// name, or a folder of the name, took its place. The tree then says less
    /// than the archive does.
    pub lost: bool,
    max_names: usize,
    name_bytes: usize,
}

impl Index {
    pub fn new(windows: bool) -> Index {
        Self::with_caps(windows, MAX_ENTRIES, MAX_NODES)
    }

    pub fn with_cap(windows: bool, cap: usize) -> Index {
        Self::with_caps(windows, cap, MAX_NODES)
    }

    /// [`Index::with_cap`] with a limit on tree items too.
    pub fn with_caps(windows: bool, cap: usize, nodes: usize) -> Index {
        Self::with_limits(windows, cap, nodes, MAX_NAME_BUDGET)
    }

    /// Items in the tree.
    pub fn node_count(&self) -> usize {
        self.nodes
    }

    /// [`Index::with_caps`] with a budget of name bytes too.
    pub fn with_limits(windows: bool, cap: usize, nodes: usize, names: usize) -> Index {
        Index {
            dirs: vec![BTreeMap::new()],
            windows,
            cap,
            max_nodes: nodes,
            max_names: names,
            ..Index::default()
        }
    }

    /// A new item will be kept: false (and the list is cut) at the limit.
    fn room(&mut self) -> bool {
        if self.nodes >= self.max_nodes {
            self.truncated = true;
            self.cut = Some(Cut::Nodes);
            return false;
        }
        self.nodes += 1;
        true
    }

    /// A new, empty folder: its number.
    fn new_dir(&mut self) -> usize {
        self.dirs.push(BTreeMap::new());
        self.dirs.len() - 1
    }

    /// Put entry number `ordinal` in the tree; false once a cap is hit
    /// (stop reading).
    pub fn add(&mut self, ordinal: usize, raw: &RawEntry) -> bool {
        if self.seen >= self.cap {
            self.truncated = true;
            self.cut = Some(Cut::Entries);
            return false;
        }
        self.name_bytes = self.name_bytes.saturating_add(raw.name.len());
        if self.name_bytes > self.max_names {
            self.truncated = true;
            self.cut = Some(Cut::Names);
            return false;
        }
        self.seen += 1;
        let Ok(parts) = normalize(&raw.name, self.windows) else {
            self.unsafe_skipped += 1;
            return true;
        };
        let Some((name, parents)) = parts.split_last() else {
            self.lost |= raw.kind != NodeKind::Dir;
            return true;
        };
        let mut cur = 0;
        for p in parents {
            cur = match self.dirs[cur].get(p).and_then(|n| n.dir) {
                Some(id) => id,
                // missing, or a file of that name: a folder with things in
                // it wins
                None => {
                    let file_there = self.dirs[cur].contains_key(p);
                    if !file_there && !self.room() {
                        return false;
                    }
                    self.lost |= file_there;
                    let id = self.new_dir();
                    let mut n = Node::made_up_dir();
                    n.dir = Some(id);
                    self.dirs[cur].insert(p.clone(), n);
                    id
                }
            };
        }
        let existing = self.dirs[cur].get(name).map(|n| n.dir);
        let mut node = Node {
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
            dir: None,
        };
        match (raw.kind, existing) {
            // a folder entry again: keep what is in it
            (NodeKind::Dir, Some(Some(id))) => node.dir = Some(id),
            // a file or link where a folder with things in it is
            (_, Some(Some(_))) => {
                self.lost = true;
                return true;
            }
            (NodeKind::Dir, _) => {
                self.lost |= existing.is_some();
                if existing.is_none() && !self.room() {
                    return false;
                }
                node.dir = Some(self.new_dir());
            }
            (_, None) => {
                if !self.room() {
                    return false;
                }
            }
            // the earlier entry of this name is gone
            (_, Some(None)) => self.lost = true,
        }
        self.dirs[cur].insert(name.clone(), node);
        true
    }

    /// The number of folder `inner`.
    fn dir_id(&self, inner: &[String]) -> Option<usize> {
        let mut cur = 0;
        for p in inner {
            cur = self.dirs[cur].get(p)?.dir?;
        }
        Some(cur)
    }

    /// What folder `inner` holds.
    pub fn children(&self, inner: &[String]) -> Option<&BTreeMap<String, Node>> {
        self.dirs.get(self.dir_id(inner)?)
    }

    pub fn node(&self, inner: &[String], name: &str) -> Option<&Node> {
        self.children(inner)?.get(name)
    }
}

/// Why a listing is not whole (or what was left out of it), for the status
/// line; `None` when nothing was.
pub fn cut_notice(index: &Index) -> Option<String> {
    let mut notes = Vec::new();
    if index.unsafe_skipped > 0 {
        notes.push(crate::tr!(
            "안전하지 않은 경로의 항목 {}개는 표시하지 않음",
            "{} entries with unsafe paths are not shown",
            index.unsafe_skipped
        ));
    }
    match index.cut {
        Some(Cut::Entries) => notes.push(crate::tr!(
            "항목이 너무 많아 {}개까지만 표시함",
            "Too many entries: only the first {} are shown",
            MAX_ENTRIES
        )),
        Some(Cut::Nodes) => notes.push(crate::tr!(
            "폴더와 파일이 너무 많아 일부만 표시함",
            "Too many folders and files: only part of them is shown"
        )),
        Some(Cut::Names) => notes.push(crate::tr!(
            "이름이 차지하는 크기가 너무 커서 일부만 표시함",
            "The names take too much room: only part of the entries is shown"
        )),
        None => {}
    }
    (!notes.is_empty()).then(|| notes.join(" · "))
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
        extra: Default::default(),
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
            extra: crate::panel::Extra {
                no_mode: n.mode == 0,
                no_size: n.kind == NodeKind::Link,
                ..Default::default()
            },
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
    pub refused: Vec<(PathBuf, String)>,
    /// The declared sizes add up to more than a `u64`: `bytes` is saturated.
    pub overflow: bool,
}

/// The items to write for `names` of folder `inner`, folders recursively.
/// Every `rel` is made of plain names only: it cannot leave the destination.
pub fn plan_extract(index: &Index, inner: &[String], names: &[String], windows: bool) -> Plan {
    let mut plan = Plan::default();
    let Some(top) = index.dir_id(inner) else {
        return plan;
    };
    // (folder number, name, path under the destination); popped in order
    let mut stack: Vec<(usize, String, PathBuf)> = names
        .iter()
        .rev()
        .map(|n| (top, n.clone(), PathBuf::from(n)))
        .collect();
    while let Some((dir, name, rel)) = stack.pop() {
        let Some(node) = index.dirs[dir].get(&name) else {
            continue;
        };
        if windows && !crate::untar::windows_part_ok(&name) {
            let why = crate::tr!(
                "Windows에서 만들 수 없는 이름: {}",
                "Windows cannot make this name: {}",
                rel.display()
            );
            plan.refused.push((rel, why));
            continue;
        }
        if node.kind == NodeKind::File && !node.encrypted {
            plan.files = plan.files.saturating_add(1);
            match plan.bytes.checked_add(node.size) {
                Some(sum) => plan.bytes = sum,
                None => {
                    plan.bytes = u64::MAX;
                    plan.overflow = true;
                }
            }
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
        if let Some(id) = node.dir {
            for child in index.dirs[id].keys().rev() {
                stack.push((id, child.clone(), rel.join(child)));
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
    fn lost_says_that_a_file_has_no_item_of_its_own() {
        let lost = |entries: &[(&str, NodeKind)]| {
            let mut idx = Index::new(false);
            for (i, (name, kind)) in entries.iter().enumerate() {
                let raw = RawEntry {
                    name: (*name).into(),
                    kind: *kind,
                    size: 1,
                    packed: 1,
                    mtime: None,
                    mode: 0,
                    encrypted: false,
                };
                assert!(idx.add(i, &raw));
            }
            idx.lost
        };
        use NodeKind::{Dir, File, Link};
        // a folder told twice, or after what is in it, loses nothing
        assert!(!lost(&[("a/x", File), ("a", Dir), ("a", Dir), ("b", File)]));
        assert!(lost(&[("a", File), ("a/x", File)]));
        assert!(lost(&[("a/x", File), ("a", File)]));
        assert!(lost(&[("a", Dir), ("a", File)]));
        assert!(lost(&[("a", File), ("a", Dir)]));
        assert!(lost(&[("a", File), ("./a", File)]));
        assert!(lost(&[("a", Link), ("a", File)]));
        assert!(lost(&[(".", File)]));
        assert!(!lost(&[("./", Dir)]));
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
    fn archive_links_have_no_known_size_and_files_do() {
        let mut i = Index::new(false);
        i.add(0, &file("f", 0));
        i.add(1, &raw("l", NodeKind::Link, 0));
        i.add(2, &raw("d/", NodeKind::Dir, 0));
        let all = list_entries(&i, &[], true).unwrap();
        let by = |n: &str| all.iter().find(|e| e.name == n).unwrap().clone();
        assert!(!by("f").extra.no_size, "an empty file really is 0 bytes");
        assert!(by("l").extra.no_size);
        let rule = crate::pattern::Rule::parse("=0").unwrap();
        let now = std::time::SystemTime::now();
        assert!(rule.selects(&crate::panel::subject(&by("f")), now));
        assert!(!rule.selects(&crate::panel::subject(&by("l")), now));
        assert!(!rule.selects(&crate::panel::subject(&by("d")), now));
    }

    #[test]
    fn rows_without_a_mode_are_marked_so_perm_can_stay_blank() {
        let mut i = Index::new(false);
        i.add(0, &file("known", 1));
        let mut nomode = file("unknown", 1);
        nomode.mode = 0;
        i.add(1, &nomode);
        let all = list_entries(&i, &[], true).unwrap();
        let by = |n: &str| all.iter().find(|e| e.name == n).unwrap().clone();
        assert!(!by("known").extra.no_mode);
        assert!(by("unknown").extra.no_mode);
        assert_eq!(crate::classic::perm_text(&by("unknown")), "");
        assert_eq!(crate::classic::perm_text(&by("known")), "rw-r--r--");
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
        assert!(p.refused[0].1.contains("a:b"));
    }

    #[test]
    fn long_and_deep_names_are_refused() {
        let ok = "a/".repeat(MAX_PARTS - 1) + "f";
        assert_eq!(normalize(&ok, false).unwrap().len(), MAX_PARTS);
        let deep = "a/".repeat(MAX_PARTS) + "f";
        assert_eq!(normalize(&deep, false), Err(Unsafe::TooLong));
        let long = "x".repeat(MAX_NAME_BYTES + 1);
        assert_eq!(normalize(&long, false), Err(Unsafe::TooLong));
        assert_eq!(
            normalize(&"x".repeat(MAX_NAME_BYTES), false).unwrap().len(),
            1
        );
        let huge = "a/".repeat(32_000) + "f";
        assert_eq!(normalize(&huge, true), Err(Unsafe::TooLong));
    }

    #[test]
    fn a_too_deep_entry_is_left_out_and_counted() {
        let mut i = Index::new(false);
        i.add(0, &file(&("a/".repeat(300) + "f"), 1));
        i.add(1, &file("ok", 1));
        assert_eq!(i.unsafe_skipped, 1);
        assert_eq!(names(&i, &[]), vec!["..", "ok"]);
    }

    #[test]
    fn many_deep_entries_stay_linear() {
        // 2000 entries 250 deep, each under its own root: a key per prefix
        // would take ~2000 * 250 * 250 bytes; this must stay small and quick
        let mut i = Index::new(false);
        for n in 0..2000 {
            let name = format!("r{n}/") + &"a/".repeat(249) + "f";
            assert!(i.add(n, &file(&name, 1)));
        }
        // one item per part (no wall-clock check: machines differ)
        assert_eq!(i.node_count(), 2000 * 251);
        assert_eq!(i.seen, 2000);
        let inner: Vec<String> = std::iter::once("r7".to_string())
            .chain(std::iter::repeat_n("a".to_string(), 249))
            .collect();
        assert_eq!(
            names(&i, &inner.iter().map(String::as_str).collect::<Vec<_>>()),
            vec!["..", "f"]
        );
    }

    #[test]
    fn the_node_cap_cuts_the_list() {
        let mut i = Index::with_caps(false, 1000, 10);
        assert!(i.add(0, &file("a/b/c/d", 1)));
        assert!(i.add(1, &file("e/f/g/h", 1)));
        let more = i.add(2, &file("i/j/k/l", 1));
        assert!(!more && i.truncated);
    }

    #[test]
    fn declared_sizes_that_overflow_are_flagged_not_wrapped() {
        let mut i = Index::new(false);
        i.add(0, &file("a", u64::MAX / 2 + 1));
        i.add(1, &file("b", u64::MAX / 2 + 1));
        let p = plan_extract(&i, &[], &["a".into(), "b".into()], false);
        assert_eq!(p.bytes, u64::MAX);
        assert!(p.overflow);
        assert_eq!(p.files, 2);
        let ok = plan_extract(&i, &[], &["a".into()], false);
        assert!(!ok.overflow);
    }

    #[test]
    fn plan_chains_of_folders_stay_cheap() {
        let name = "a/".repeat(250) + "f";
        let mut i = Index::new(false);
        i.add(0, &file(&name, 1));
        let p = plan_extract(&i, &[], &["a".into()], false);
        assert_eq!(p.items.len(), 251);
        assert_eq!(p.files, 1);
    }

    #[test]
    fn the_name_budget_cuts_the_list() {
        let mut i = Index::with_limits(false, 1000, 1000, 30);
        assert!(i.add(0, &file(&"a".repeat(20), 1)));
        assert!(!i.add(1, &file(&"b".repeat(20), 1)));
        assert!(i.truncated);
        assert_eq!(i.cut, Some(Cut::Names));
        assert_eq!(names(&i, &[]), vec!["..", &"a".repeat(20)]);
    }

    #[test]
    fn the_notice_says_what_cut_the_list() {
        let mut i = Index::with_caps(false, 1, 1000);
        i.add(0, &file("a", 1));
        i.add(1, &file("b", 1));
        assert_eq!(i.cut, Some(Cut::Entries));
        let n = cut_notice(&i).unwrap();
        assert!(n.contains(&MAX_ENTRIES.to_string()), "{n}");
        let mut i = Index::with_caps(false, 1000, 2);
        i.add(0, &file("a/b/c", 1));
        assert_eq!(i.cut, Some(Cut::Nodes));
        let n = cut_notice(&i).unwrap();
        assert!(!n.contains(&MAX_ENTRIES.to_string()), "{n}");
        let mut i = Index::with_limits(false, 1000, 1000, 3);
        i.add(0, &file("abcd", 1));
        assert!(cut_notice(&i).unwrap().contains("이름"));
        let mut i = Index::new(false);
        i.add(0, &file("/abs", 1));
        assert!(cut_notice(&i).unwrap().contains('1'));
        assert_eq!(cut_notice(&Index::new(false)), None);
    }

    #[test]
    fn deep_entries_cost_one_item_per_part() {
        let mut i = Index::new(false);
        for n in 0..50 {
            i.add(n, &file(&(format!("r{n}/") + &"a/".repeat(249) + "f"), 1));
        }
        assert_eq!(i.node_count(), 50 * 251);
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

    #[test]
    fn the_folder_is_called_as_the_archive_without_its_ending() {
        for windows in [false, true] {
            for (name, stem) in [
                ("a.zip", "a"),
                ("A.TAR.GZ", "A"),
                ("a.Tgz", "a"),
                ("a.tar", "a"),
                ("a.b.zip", "a.b"),
                ("한글 자료.zip", "한글 자료"),
                ("\u{1112}\u{1161}\u{11AB}.zip", "\u{1112}\u{1161}\u{11AB}"),
                // never a name that leads elsewhere
                ("...zip", "archive"),
                ("..zip", "archive"),
                (".zip", "archive"),
            ] {
                assert_eq!(unpack_stem(name, windows), stem, "{name} {windows}");
            }
        }
        assert_eq!(kind_of(".zip"), None);
    }

    #[test]
    fn on_windows_the_folder_name_is_one_windows_can_make() {
        for (name, unix, windows) in [
            ("a .zip", "a ", "a"),
            ("a..zip", "a.", "a"),
            (" . .zip", " . ", "archive"),
            ("con.zip", "con", "_con"),
            ("LPT1.tar.gz", "LPT1", "_LPT1"),
            ("a:b?.zip", "a:b?", "a_b_"),
            ("con:.zip", "con:", "con_"),
        ] {
            assert_eq!(unpack_stem(name, false), unix, "{name}");
            assert_eq!(unpack_stem(name, true), windows, "{name}");
        }
    }

    #[test]
    fn a_taken_name_gets_a_number() {
        assert_eq!(free_name("a", |_| false), "a");
        assert_eq!(free_name("a", |n| n == "a"), "a (2)");
        assert_eq!(free_name("a", |n| n == "a" || n == "a (2)"), "a (3)");
        // composed or not, and in either case, it is the same name
        assert_eq!(name_key("\u{1112}\u{1161}\u{11AB} A"), name_key("한 a"));
    }

    fn top(names: &[&str], dest: &str, stem: &str) -> (Vec<String>, Vec<String>) {
        whole_top(&idx(names), dest, stem, true)
    }

    fn owned(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_top_folder_of_the_same_name_is_not_made_twice() {
        let peeled = (owned(&["a"]), owned(&["x", "y"]));
        let files = ["a/x", "a/y"];
        assert_eq!(top(&files, "a", "a"), peeled);
        assert_eq!(top(&files, "a (2)", "a"), peeled, "the archive's name");
        assert_eq!(top(&files, "a", "b"), peeled, "the folder's name");
        assert_eq!(top(&files, "b", "b"), (vec![], owned(&["a"])));
        // a folder with other things in it gets the folder, not its files
        let old = |dest| whole_top(&idx(&files), dest, "a", false);
        assert_eq!(old("other"), (vec![], owned(&["a"])));
        assert_eq!(old("a"), peeled, "it is that folder");
        let nfd = ["\u{1112}\u{1161}\u{11AB}/x"];
        assert_eq!(top(&nfd, "한", "한").1, owned(&["x"]));
    }

    #[test]
    fn mac_extras_go_only_where_the_folder_is_peeled() {
        let names = ["a/x", "__MACOSX/a/._x", "._a"];
        assert_eq!(top(&names, "a", "a"), (owned(&["a"]), owned(&["x"])));
        assert_eq!(
            top(&names, "b", "b"),
            (vec![], owned(&["._a", "__MACOSX", "a"])),
            "nothing is left out silently"
        );
        // a `._x` without its `x` is a file like any other
        assert_eq!(top(&["a/x", "._z"], "a", "a").0, Vec::<String>::new());
    }

    #[test]
    fn what_is_not_one_folder_is_written_as_it_is() {
        assert_eq!(top(&["a/x", "b"], "a", "a"), (vec![], owned(&["a", "b"])));
        assert_eq!(top(&["a"], "a", "a"), (vec![], owned(&["a"])), "a file");
        assert_eq!(top(&[], "a", "a"), (vec![], vec![]));
        // an empty folder of the archive is kept: it is the folder itself
        // when that is its name, and is made inside when it is not
        assert_eq!(top(&["a/"], "a", "a"), (owned(&["a"]), vec![]));
        assert_eq!(top(&["a/"], "c", "a"), (vec![], owned(&["a"])));
    }

    #[test]
    fn seven_zip_and_egg_names_are_archives() {
        assert_eq!(kind_of("a.7z"), Some(Kind::SevenZ));
        assert_eq!(kind_of("한 글.7Z"), Some(Kind::SevenZ));
        assert_eq!(kind_of("A.EGG"), Some(Kind::Egg));
        assert_eq!(kind_of("a.vol2.egg"), Some(Kind::Egg));
        for name in [".7z", ".egg", "a.7z.txt", "egg"] {
            assert_eq!(kind_of(name), None, "{name}");
        }
        assert_eq!(pack_kind_of("a.7z"), Some(Kind::SevenZ));
        assert_eq!(pack_kind_of("a.egg"), None, "only opened");
    }

    #[test]
    fn the_folder_of_a_7z_or_egg_drops_the_ending_and_the_volume() {
        for (name, stem) in [
            ("a.7z", "a"),
            ("it's 한 글.7Z", "it's 한 글"),
            ("a.egg", "a"),
            ("a.vol1.egg", "a"),
            ("a.b.VOL12.EGG", "a.b"),
            ("vol1.egg", "vol1"),
            (".vol1.egg", ".vol1"),
        ] {
            assert_eq!(unpack_stem(name, false), stem, "{name}");
        }
    }

    #[test]
    fn a_volume_has_a_number_and_siblings() {
        assert_eq!(volume_of("x.vol2.egg"), Some(2));
        assert_eq!(volume_of("한 글.VOL02.EGG"), Some(2));
        for name in ["x.egg", "x.vol.egg", "x.vol0.egg", "x.vol2.zip", "vol2.egg"] {
            assert_eq!(volume_of(name), None, "{name}");
        }
        assert_eq!(volume_name("x.vol2.egg", 1).as_deref(), Some("x.vol1.egg"));
        assert_eq!(
            volume_name("한 글.Vol09.Egg", 10).as_deref(),
            Some("한 글.Vol10.Egg")
        );
        assert_eq!(
            volume_name("x.vol02.egg", 1).as_deref(),
            Some("x.vol01.egg")
        );
        assert_eq!(volume_name("x.egg", 1), None);
    }

    #[test]
    fn a_set_chosen_by_several_volumes_is_taken_once() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let chosen = paths(&[
            "/a/s.vol3.egg",
            "/a/s.vol2.egg",
            "/b/s.vol2.egg",
            "/a/t.egg",
        ]);
        assert_eq!(
            one_of_each_set(chosen),
            paths(&["/a/s.vol2.egg", "/b/s.vol2.egg", "/a/t.egg"])
        );
    }
}
