//! Favorite folders (kept in `favorites.toml`) and the folders visited in
//! this run (most recent first).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// How many visited folders the history keeps.
pub const HISTORY_CAP: usize = 50;

/// Most recent first, each folder once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    paths: VecDeque<PathBuf>,
}

impl History {
    /// Record a visit: `path` moves to the front.
    pub fn visit(&mut self, path: &Path) {
        self.paths.retain(|p| p != path);
        self.paths.push_front(path.to_path_buf());
        self.paths.truncate(HISTORY_CAP);
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        self.paths.iter().cloned().collect()
    }
}

/// One row of the hotlist (the F11 list): a folder with an optional label,
/// or a separator line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotEntry {
    Dir {
        path: PathBuf,
        label: Option<String>,
    },
    Separator,
}

/// A label on one line, no edge blanks; `None` when nothing is left.
fn clean_label(label: &str) -> Option<String> {
    let one: String = label
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let one = one.trim();
    (!one.is_empty()).then(|| one.to_string())
}

impl HotEntry {
    pub fn dir(path: impl Into<PathBuf>, label: Option<&str>) -> Self {
        HotEntry::Dir {
            path: path.into(),
            label: label.and_then(clean_label),
        }
    }

    pub fn is_separator(&self) -> bool {
        matches!(self, HotEntry::Separator)
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            HotEntry::Dir { path, .. } => Some(path),
            HotEntry::Separator => None,
        }
    }

    pub fn label(&self) -> Option<&str> {
        match self {
            HotEntry::Dir { label, .. } => label.as_deref(),
            HotEntry::Separator => None,
        }
    }
}

/// How many entries have a quick number (1-9).
pub const HOT_NUMBERS: usize = 9;

/// The favorite folders in the order the user keeps them. Pure list
/// logic: positions are indexes into [`Hotlist::entries`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hotlist {
    entries: Vec<HotEntry>,
}

impl Hotlist {
    /// Keeps the order; a folder listed twice stays at its first place.
    pub fn from_entries(items: Vec<HotEntry>) -> Self {
        let mut out = Self::default();
        for e in items {
            match e {
                HotEntry::Dir { path, label } => {
                    if !out.contains(&path) {
                        out.entries.push(HotEntry::Dir { path, label });
                    }
                }
                HotEntry::Separator => out.entries.push(HotEntry::Separator),
            }
        }
        out
    }

    pub fn entries(&self) -> &[HotEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, path: &Path) -> bool {
        self.entries.iter().any(|e| e.path() == Some(path))
    }

    /// Add a folder at the end; `false` when it is already there.
    pub fn add(&mut self, path: &Path, label: Option<&str>) -> bool {
        if self.contains(path) {
            return false;
        }
        self.entries.push(HotEntry::dir(path, label));
        true
    }

    /// Set (or, with `None` / blank text, clear) the label of the folder at
    /// `index`. `false` for a separator or a bad index.
    pub fn set_label(&mut self, index: usize, label: Option<&str>) -> bool {
        match self.entries.get_mut(index) {
            Some(HotEntry::Dir { label: l, .. }) => {
                *l = label.and_then(clean_label);
                true
            }
            _ => false,
        }
    }

    pub fn remove(&mut self, index: usize) -> Option<HotEntry> {
        (index < self.entries.len()).then(|| self.entries.remove(index))
    }

    /// Swap the entry with its neighbour above (`delta` < 0) or below;
    /// the new index, or `None` at an edge.
    pub fn move_by(&mut self, index: usize, delta: isize) -> Option<usize> {
        let to = index.checked_add_signed(delta)?;
        if index >= self.entries.len() || to >= self.entries.len() {
            return None;
        }
        self.entries.swap(index, to);
        Some(to)
    }

    /// A separator below `index`; its index. Not below a separator and not
    /// next to another one.
    pub fn insert_separator_after(&mut self, index: usize) -> Option<usize> {
        let here = self.entries.get(index)?;
        if here.is_separator()
            || self
                .entries
                .get(index + 1)
                .is_some_and(HotEntry::is_separator)
        {
            return None;
        }
        self.entries.insert(index + 1, HotEntry::Separator);
        Some(index + 1)
    }

    /// The quick number (1-9) of the entry at `index`: the first nine
    /// folders count, separators do not.
    pub fn number_of(&self, index: usize) -> Option<usize> {
        let e = self.entries.get(index)?;
        if e.is_separator() {
            return None;
        }
        let n = self.entries[..index]
            .iter()
            .filter(|e| !e.is_separator())
            .count()
            + 1;
        (n <= HOT_NUMBERS).then_some(n)
    }

    /// The index of the folder with quick number `n` (1-9).
    pub fn index_of_number(&self, n: usize) -> Option<usize> {
        if n == 0 || n > HOT_NUMBERS {
            return None;
        }
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.is_separator())
            .nth(n - 1)
            .map(|(i, _)| i)
    }

    /// The folder with quick number `n`.
    pub fn numbered(&self, n: usize) -> Option<&Path> {
        self.entries.get(self.index_of_number(n)?)?.path()
    }

    /// Folders with their labels, separators left out.
    pub fn places(&self) -> Vec<(PathBuf, Option<String>)> {
        self.entries
            .iter()
            .filter_map(|e| Some((e.path()?.to_path_buf(), e.label().map(String::from))))
            .collect()
    }
}

pub fn favorites_file(dir: &Path) -> PathBuf {
    dir.join("favorites.toml")
}

/// `favorites.toml`: `paths` is the old list (kept for an older hdir),
/// `entries` the full one. Fields that are not known are ignored.
#[derive(Deserialize, Default)]
#[serde(default)]
struct FavoritesFile {
    paths: Vec<String>,
    entries: Option<Vec<EntryFile>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EntryFile {
    path: Option<String>,
    label: Option<String>,
    separator: bool,
}

/// The favorites in `text`; problems become warnings (an unreadable file
/// gives an empty list, never an error).
pub fn parse_favorites(text: &str) -> (Hotlist, Vec<String>) {
    match toml::from_str::<FavoritesFile>(text) {
        Ok(f) => {
            let mut warnings = Vec::new();
            let items = match f.entries {
                Some(entries) => entries
                    .into_iter()
                    .filter_map(|e| match (e.separator, e.path) {
                        (true, _) => Some(HotEntry::Separator),
                        (false, Some(p)) => Some(HotEntry::dir(p, e.label.as_deref())),
                        (false, None) => {
                            warnings.push(crate::tr!(
                                "favorites.toml: 경로 없는 항목은 건너뜀",
                                "favorites.toml: an entry without a path is skipped"
                            ));
                            None
                        }
                    })
                    .collect(),
                None => f
                    .paths
                    .into_iter()
                    .map(|p| HotEntry::dir(p, None))
                    .collect(),
            };
            (Hotlist::from_entries(items), warnings)
        }
        Err(e) => {
            let msg = e.to_string();
            let first = msg.lines().next().unwrap_or("parse error").to_string();
            (
                Hotlist::default(),
                vec![crate::tr!(
                    "favorites.toml 해석 실패: {first}",
                    "favorites.toml could not be read: {first}"
                )],
            )
        }
    }
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// The file text for `list`. A path that is not valid UTF-8 cannot be
/// written to TOML: an error names it.
pub fn favorites_toml(list: &Hotlist) -> Result<String, String> {
    let mut paths = Vec::new();
    let mut tables = String::new();
    for e in list.entries() {
        match e {
            HotEntry::Separator => tables.push_str("\n[[entries]]\nseparator = true\n"),
            HotEntry::Dir { path, label } => {
                let s = path.to_str().ok_or_else(|| {
                    crate::tr!(
                        "UTF-8이 아닌 경로는 저장할 수 없음: {}",
                        "A path that is not UTF-8 cannot be saved: {}",
                        path.to_string_lossy()
                    )
                })?;
                paths.push(toml_str(s));
                tables.push_str(&format!("\n[[entries]]\npath = {}\n", toml_str(s)));
                if let Some(l) = label {
                    tables.push_str(&format!("label = {}\n", toml_str(l)));
                }
            }
        }
    }
    let mut out = String::from(
        "# hdir favorites (F11)\n# `paths` is for older versions; `entries` wins when present.\npaths = [\n",
    );
    for p in paths {
        out.push_str(&format!("  {p},\n"));
    }
    out.push_str("]\n");
    out.push_str(&tables);
    Ok(out)
}

/// Read `<dir>/favorites.toml`. No file: an empty list, no warning.
pub fn load_favorites(dir: Option<&Path>) -> (Hotlist, Vec<String>) {
    let Some(dir) = dir else {
        return (Hotlist::default(), Vec::new());
    };
    match std::fs::read_to_string(favorites_file(dir)) {
        Ok(t) => parse_favorites(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Hotlist::default(), Vec::new()),
        Err(e) => (
            Hotlist::default(),
            vec![crate::tr!(
                "favorites.toml 읽기 실패: {e}",
                "favorites.toml could not be read: {e}"
            )],
        ),
    }
}

/// Write the list to `<dir>/favorites.toml` (creating `dir`), replacing the
/// file atomically (a temporary file with its own name, then a rename, so
/// two running hdir never leave a half-written file). Blocking: run off the
/// UI thread.
pub fn save_favorites(dir: &Path, list: &Hotlist) -> Result<(), String> {
    let text = favorites_toml(list)?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    crate::config::write_atomic(&favorites_file(dir), &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_keeps_the_latest_visit_once_and_is_capped() {
        let mut h = History::default();
        for p in ["/a", "/b", "/a", "/c"] {
            h.visit(Path::new(p));
        }
        assert_eq!(h.paths(), ["/c", "/a", "/b"].map(PathBuf::from));
        for i in 0..HISTORY_CAP + 10 {
            h.visit(&PathBuf::from(format!("/d{i}")));
        }
        assert_eq!(h.paths().len(), HISTORY_CAP);
        assert_eq!(
            h.paths()[0],
            PathBuf::from(format!("/d{}", HISTORY_CAP + 9))
        );
    }

    fn dir(p: &str) -> HotEntry {
        HotEntry::dir(p, None)
    }

    fn labeled(p: &str, l: &str) -> HotEntry {
        HotEntry::dir(p, Some(l))
    }

    fn list(items: Vec<HotEntry>) -> Hotlist {
        Hotlist::from_entries(items)
    }

    fn paths(l: &Hotlist) -> Vec<String> {
        l.entries()
            .iter()
            .map(|e| match e {
                HotEntry::Dir { path, .. } => path.display().to_string(),
                HotEntry::Separator => "-".into(),
            })
            .collect()
    }

    #[test]
    fn an_old_file_with_only_paths_loads_unchanged() {
        let (l, w) = parse_favorites(
            "# hdir favorites (F11)\npaths = [\n  \"/a\",\n  \"/홈/내 문서\",\n]\n",
        );
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(l.entries(), [dir("/a"), dir("/홈/내 문서")]);
        assert_eq!(parse_favorites("").0, Hotlist::default());
        let (l, _) = parse_favorites("paths = [\"/a\", \"/a\"]\n");
        assert_eq!(l.len(), 1, "duplicates are dropped");
        let (l, w) = parse_favorites("paths = [1, 2]\n");
        assert!(l.is_empty() && w.len() == 1, "{w:?}");
    }

    #[test]
    fn labels_and_separators_round_trip_with_hard_names() {
        let l = list(vec![
            labeled("/홈/내 문서", "문서 \"중요\""),
            HotEntry::Separator,
            dir("/a \"q\" b"),
            labeled("/x\\y", "줄\n바꿈"),
            dir("C:\\Users\\me"),
            dir("/줄\n바꿈/폴더"),
        ]);
        let text = favorites_toml(&l).unwrap();
        let (back, w) = parse_favorites(&text);
        assert!(w.is_empty(), "{w:?}\n{text}");
        assert_eq!(back, l, "{text}");
    }

    #[test]
    fn the_file_still_has_paths_for_an_older_hdir() {
        let l = list(vec![labeled("/a", "A"), HotEntry::Separator, dir("/b")]);
        let text = favorites_toml(&l).unwrap();
        let old: toml::Table = toml::from_str(&text).unwrap();
        let old_paths: Vec<&str> = old["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(old_paths, ["/a", "/b"], "no separator, no label");
    }

    #[test]
    fn entries_win_over_paths_and_unknown_fields_are_tolerated() {
        let text = "paths = [\"/old\"]\nfuture = 3\n\n[[entries]]\npath = \"/new\"\nlabel = \"N\"\ncolor = \"red\"\n\n[[entries]]\nseparator = true\nnote = 1\n\n[[entries]]\nlabel = \"no path\"\n";
        let (l, w) = parse_favorites(text);
        assert_eq!(l.entries(), [labeled("/new", "N"), HotEntry::Separator]);
        assert_eq!(w.len(), 1, "the entry without a path is reported: {w:?}");
    }

    #[test]
    fn an_empty_label_is_no_label() {
        let (l, _) = parse_favorites("[[entries]]\npath = \"/a\"\nlabel = \"  \"\n");
        assert_eq!(l.entries(), [dir("/a")]);
    }

    #[test]
    fn adding_skips_a_known_path_even_with_a_label() {
        let mut l = list(vec![dir("/a")]);
        assert!(!l.add(Path::new("/a"), Some("again")));
        assert!(l.add(Path::new("/b"), Some(" 비 ")));
        assert_eq!(l.entries()[1], labeled("/b", "비"));
        assert!(l.contains(Path::new("/b")));
    }

    #[test]
    fn a_label_is_set_cleared_and_kept_to_one_line() {
        let mut l = list(vec![dir("/a"), HotEntry::Separator]);
        assert!(l.set_label(0, Some("집")));
        assert_eq!(l.entries()[0], labeled("/a", "집"));
        assert!(l.set_label(0, Some("a\nb\tc")));
        assert_eq!(l.entries()[0], labeled("/a", "a b c"));
        assert!(l.set_label(0, Some("   ")), "blank clears");
        assert_eq!(l.entries()[0], dir("/a"));
        assert!(l.set_label(0, Some("x")));
        assert!(l.set_label(0, None));
        assert_eq!(l.entries()[0], dir("/a"));
        assert!(!l.set_label(1, Some("x")), "not on a separator");
        assert!(!l.set_label(9, Some("x")), "not past the end");
    }

    #[test]
    fn moving_stops_at_the_edges() {
        let mut l = list(vec![dir("/a"), dir("/b"), dir("/c")]);
        assert_eq!(l.move_by(0, -1), None);
        assert_eq!(l.move_by(2, 1), None);
        assert_eq!(l.move_by(9, 1), None);
        assert_eq!(paths(&l), ["/a", "/b", "/c"]);
        assert_eq!(l.move_by(0, 1), Some(1));
        assert_eq!(paths(&l), ["/b", "/a", "/c"]);
        assert_eq!(l.move_by(2, -1), Some(1));
        assert_eq!(paths(&l), ["/b", "/c", "/a"]);
    }

    #[test]
    fn a_separator_goes_below_and_not_twice() {
        let mut l = list(vec![dir("/a"), dir("/b")]);
        assert_eq!(l.insert_separator_after(0), Some(1));
        assert_eq!(paths(&l), ["/a", "-", "/b"]);
        assert_eq!(l.insert_separator_after(0), None, "one is already there");
        assert_eq!(l.insert_separator_after(1), None, "not below a separator");
        assert_eq!(l.insert_separator_after(2), Some(3), "at the end");
        assert_eq!(paths(&l), ["/a", "-", "/b", "-"]);
        assert!(l.remove(1).is_some());
        assert_eq!(paths(&l), ["/a", "/b", "-"]);
        assert!(l.remove(7).is_none());
    }

    #[test]
    fn numbers_skip_separators_and_stop_at_nine() {
        let mut items = vec![dir("/0"), HotEntry::Separator];
        items.extend((1..12).map(|i| dir(&format!("/{i}"))));
        let l = list(items);
        assert_eq!(l.number_of(0), Some(1));
        assert_eq!(l.number_of(1), None, "a separator");
        assert_eq!(l.number_of(2), Some(2));
        assert_eq!(l.number_of(9), Some(9));
        assert_eq!(l.number_of(10), None, "the tenth has no digit");
        assert_eq!(l.numbered(1), Some(Path::new("/0")));
        assert_eq!(l.numbered(2), Some(Path::new("/1")));
        assert_eq!(l.numbered(9), Some(Path::new("/8")));
        assert_eq!(l.numbered(0), None);
        assert_eq!(l.numbered(10), None);
        assert_eq!(list(vec![dir("/a")]).numbered(2), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_non_utf8_path_is_refused_by_name() {
        use std::os::unix::ffi::OsStrExt;
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/x\xff"));
        assert!(favorites_toml(&list(vec![HotEntry::dir(bad, None)])).is_err());
    }

    #[test]
    fn save_and_load_through_the_config_dir() {
        let t = tempfile::tempdir().unwrap();
        let dir_ = t.path().join("new-config");
        let l = list(vec![labeled("/srv/공유 폴더", "공유"), HotEntry::Separator]);
        save_favorites(&dir_, &l).unwrap();
        assert_eq!(load_favorites(Some(&dir_)), (l.clone(), Vec::new()));
        save_favorites(&dir_, &list(vec![dir("/z")])).unwrap();
        assert_eq!(load_favorites(Some(&dir_)).0.len(), 1, "replaced");
        let left: Vec<_> = std::fs::read_dir(&dir_).unwrap().collect();
        assert_eq!(left.len(), 1, "no temp file stays: {left:?}");
        assert_eq!(
            load_favorites(Some(&t.path().join("none"))),
            (Hotlist::default(), Vec::new())
        );
        assert_eq!(load_favorites(None), (Hotlist::default(), Vec::new()));
    }
}
