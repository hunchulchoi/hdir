//! Favorite folders (kept in `favorites.toml`) and the folders visited in
//! this run (most recent first).

use std::collections::{HashMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::Deserialize;

use crate::dircmp::NameRule;
use crate::favmark::{self, FavMarks};
use crate::platform::shown_path;

/// Folders moved from `.0` to `.1`, for paths written down before: a path
/// that is a moved one, or lies below it, gets the new start (whole path
/// components). All pairs count at once.
pub struct Follow(HashMap<PathBuf, PathBuf>);

impl Follow {
    pub fn new(moves: &[(PathBuf, PathBuf)]) -> Self {
        let map = moves
            .iter()
            // (a name that is not UTF-8 cannot be written: the old one stays)
            .filter(|(_, to)| to.to_str().is_some())
            .map(|(from, to)| (shown_path(from), shown_path(to)))
            .collect();
        Self(map)
    }

    pub fn path(&self, p: &mut PathBuf) {
        let shown = shown_path(p);
        let found = shown.ancestors().find_map(|a| self.0.get_key_value(a));
        let Some((from, to)) = found else {
            return;
        };
        match shown.strip_prefix(from) {
            // (joining an empty rest would add a separator)
            Ok(rest) if rest.as_os_str().is_empty() => p.clone_from(to),
            Ok(rest) => *p = to.join(rest),
            Err(_) => {}
        }
    }

    pub fn entry(&self, e: &mut HotEntry) {
        match e {
            HotEntry::Dir { path, .. } => self.path(path),
            HotEntry::Pair { left, right, .. } => {
                self.path(left);
                self.path(right);
            }
            HotEntry::Separator => {}
        }
    }
}

/// Folders that are being (or have been) deleted. A path is under them when
/// it is one of them or lies below one (whole path components), with names
/// matched as the ★ marks match them ([`crate::favmark`]). Folding can only
/// make this hold more: nothing is removed before the disk is asked.
pub struct Under {
    folders: HashMap<String, PathBuf>,
    windows: bool,
    names: NameRule,
}

impl Under {
    pub fn new(folders: &[PathBuf]) -> Self {
        Self::with_rule(folders, cfg!(windows), NameRule::platform())
    }

    pub fn with_rule(folders: &[PathBuf], windows: bool, names: NameRule) -> Self {
        let folders = folders
            .iter()
            .filter_map(|p| Some((favmark::key(p, windows, names)?, p.clone())))
            .collect();
        Self {
            folders,
            windows,
            names,
        }
    }

    pub fn holds(&self, path: &Path) -> bool {
        !self.over(path).is_empty()
    }

    /// The folders that `path` is, or lies in. None for a path with `..` in
    /// it: what it names cannot be told from the text.
    pub fn over(&self, path: &Path) -> Vec<&Path> {
        let dots = path.components().any(|c| c == Component::ParentDir);
        let key = favmark::key(path, self.windows, self.names);
        let Some(key) = key.filter(|_| !dots) else {
            return Vec::new();
        };
        let sep = if self.windows { '\\' } else { '/' };
        // (the separators a path starts with are a folder of their own: `/`)
        let lead = key.len() - key.trim_start_matches(sep).len();
        let above = key
            .match_indices(sep)
            .flat_map(|(i, _)| [Some(&key[..i]), (i < lead).then(|| &key[..=i])])
            .flatten();
        std::iter::once(key.as_str())
            .chain(above)
            .filter_map(|k| self.folders.get(k))
            .map(PathBuf::as_path)
            .collect()
    }
}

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
/// a left + right folder pair (both panels move at once), or a separator
/// line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotEntry {
    Dir {
        path: PathBuf,
        label: Option<String>,
    },
    Pair {
        left: PathBuf,
        right: PathBuf,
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

    pub fn pair(left: impl Into<PathBuf>, right: impl Into<PathBuf>, label: Option<&str>) -> Self {
        HotEntry::Pair {
            left: left.into(),
            right: right.into(),
            label: label.and_then(clean_label),
        }
    }

    pub fn is_separator(&self) -> bool {
        matches!(self, HotEntry::Separator)
    }

    /// The folder of a [`HotEntry::Dir`] (`None` for a pair or a separator).
    pub fn path(&self) -> Option<&Path> {
        match self {
            HotEntry::Dir { path, .. } => Some(path),
            _ => None,
        }
    }

    /// The (left, right) folders of a [`HotEntry::Pair`].
    pub fn pair_paths(&self) -> Option<(&Path, &Path)> {
        match self {
            HotEntry::Pair { left, right, .. } => Some((left, right)),
            _ => None,
        }
    }

    /// The folder, or both of a pair.
    fn sides(&self) -> impl Iterator<Item = &Path> {
        let pair = self.pair_paths();
        let sides = [self.path(), pair.map(|p| p.0), pair.map(|p| p.1)];
        sides.into_iter().flatten()
    }

    pub fn label(&self) -> Option<&str> {
        match self {
            HotEntry::Dir { label, .. } | HotEntry::Pair { label, .. } => label.as_deref(),
            HotEntry::Separator => None,
        }
    }

    /// Both entries point at the same place(s), whatever their labels.
    /// Separators are never "the same".
    pub fn same_place(&self, other: &HotEntry) -> bool {
        match (self, other) {
            (HotEntry::Dir { path: a, .. }, HotEntry::Dir { path: b, .. }) => a == b,
            (
                HotEntry::Pair {
                    left: l1,
                    right: r1,
                    ..
                },
                HotEntry::Pair {
                    left: l2,
                    right: r2,
                    ..
                },
            ) => l1 == l2 && r1 == r2,
            _ => false,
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
    marks: MarksCache,
}

/// [`Hotlist::marks`] once built; emptied when the folders change. It is
/// derived from the entries, so it takes no part in comparing lists.
#[derive(Debug, Clone, Default)]
struct MarksCache(OnceLock<Arc<FavMarks>>);

impl PartialEq for MarksCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for MarksCache {}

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
                pair @ HotEntry::Pair { .. } => {
                    if !out.entries.iter().any(|e| e.same_place(&pair)) {
                        out.entries.push(pair);
                    }
                }
                HotEntry::Separator => out.entries.push(HotEntry::Separator),
            }
        }
        out.normalize(0);
        out
    }

    /// No separator first, last or next to another. Returns where the
    /// entry that was at `track` is now (the nearest one when it is gone).
    fn normalize(&mut self, track: usize) -> usize {
        let old = std::mem::take(&mut self.entries);
        let mut tracked = None;
        for (i, e) in old.into_iter().enumerate() {
            let skip = e.is_separator() && self.entries.last().is_none_or(HotEntry::is_separator);
            if !skip {
                if i == track {
                    tracked = Some(self.entries.len());
                }
                self.entries.push(e);
            }
        }
        while self.entries.last().is_some_and(HotEntry::is_separator) {
            self.entries.pop();
        }
        let last = self.entries.len().saturating_sub(1);
        tracked.unwrap_or(track).min(last)
    }

    /// The folders to mark in lists (see [`crate::favmark`]).
    pub fn marks(&self) -> Arc<FavMarks> {
        let built = self
            .marks
            .0
            .get_or_init(|| Arc::new(FavMarks::build(&self.entries)));
        Arc::clone(built)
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

    pub fn contains_pair(&self, left: &Path, right: &Path) -> bool {
        self.entries
            .iter()
            .any(|e| e.pair_paths() == Some((left, right)))
    }

    /// Add a left + right pair at the end; `false` when that pair is
    /// already there (a plain folder never counts as the same).
    pub fn add_pair(&mut self, left: &Path, right: &Path, label: Option<&str>) -> bool {
        if self.contains_pair(left, right) {
            return false;
        }
        self.entries.push(HotEntry::pair(left, right, label));
        self.marks = Default::default();
        true
    }

    /// The index of the entry that points where `like` does.
    pub fn position_of(&self, like: &HotEntry) -> Option<usize> {
        self.entries.iter().position(|e| e.same_place(like))
    }

    /// Add a folder at the end; `false` when it is already there.
    pub fn add(&mut self, path: &Path, label: Option<&str>) -> bool {
        if self.contains(path) {
            return false;
        }
        self.entries.push(HotEntry::dir(path, label));
        self.marks = Default::default();
        true
    }

    /// Set (or, with `None` / blank text, clear) the label of the folder at
    /// `index`. `false` for a separator or a bad index.
    pub fn set_label(&mut self, index: usize, label: Option<&str>) -> bool {
        match self.entries.get_mut(index) {
            Some(HotEntry::Dir { label: l, .. } | HotEntry::Pair { label: l, .. }) => {
                *l = label.and_then(clean_label);
                true
            }
            _ => false,
        }
    }

    pub fn remove(&mut self, index: usize) -> Option<HotEntry> {
        if index >= self.entries.len() {
            return None;
        }
        let e = self.entries.remove(index);
        self.marks = Default::default();
        self.normalize(0);
        Some(e)
    }

    /// Swap the entry with its neighbour above (`delta` < 0) or below;
    /// the new index, or `None` at an edge.
    pub fn move_by(&mut self, index: usize, delta: isize) -> Option<usize> {
        let to = index.checked_add_signed(delta)?;
        if index >= self.entries.len() || to >= self.entries.len() {
            return None;
        }
        self.entries.swap(index, to);
        Some(self.normalize(to))
    }

    /// A separator below `index`; its index. Not below a separator and not
    /// next to another one.
    pub fn insert_separator_after(&mut self, index: usize) -> Option<usize> {
        let here = self.entries.get(index)?;
        // not below a separator, not above one, not at the very end
        if here.is_separator()
            || self
                .entries
                .get(index + 1)
                .is_none_or(HotEntry::is_separator)
        {
            return None;
        }
        self.entries.insert(index + 1, HotEntry::Separator);
        Some(index + 1)
    }

    /// The quick number (1-9) of the entry at `index`: the first nine
    /// folders and pairs count, separators do not.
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

    /// The folder with quick number `n` (`None` when that entry is a pair).
    pub fn numbered(&self, n: usize) -> Option<&Path> {
        self.numbered_entry(n)?.path()
    }

    /// The entry (folder or pair) with quick number `n`.
    pub fn numbered_entry(&self, n: usize) -> Option<&HotEntry> {
        self.entries.get(self.index_of_number(n)?)
    }

    /// Follow folders moved from `.0` to `.1`: every path that is a moved
    /// one, or lies below it, gets the new start (whole path components).
    /// All pairs count at once, so a swap of two names works. `true` when
    /// the list changed.
    pub fn retarget(&mut self, moves: &[(PathBuf, PathBuf)]) -> bool {
        let follow = Follow::new(moves);
        let mut entries = self.entries.clone();
        for e in &mut entries {
            follow.entry(e);
        }
        if entries == self.entries {
            return false;
        }
        *self = Self::from_entries(entries);
        true
    }

    /// The entries with a folder in `under`, each with the first such side.
    pub fn entries_within(&self, under: &Under) -> Vec<(&HotEntry, &Path)> {
        self.entries
            .iter()
            .filter_map(|e| Some((e, e.sides().find(|p| under.holds(p))?)))
            .collect()
    }

    /// Every folder of an entry that is in `under`.
    pub fn paths_within(&self, under: &Under) -> Vec<PathBuf> {
        let sides = self.entries.iter().flat_map(HotEntry::sides);
        let within = sides.filter(|p| under.holds(p));
        within.map(Path::to_path_buf).collect()
    }

    /// Remove the entries with one of exactly these folders; `true` when
    /// there were.
    pub fn remove_paths(&mut self, gone: &[PathBuf]) -> bool {
        let before = self.entries.len();
        let is_gone = |p: &Path| gone.iter().any(|g| g == p);
        self.entries.retain(|e| !e.sides().any(is_gone));
        if self.entries.len() == before {
            return false;
        }
        self.marks = Default::default();
        self.normalize(0);
        true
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
    paths: Option<Vec<String>>,
    entries: Option<Vec<EntryFile>>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EntryFile {
    path: Option<String>,
    left: Option<String>,
    right: Option<String>,
    label: Option<String>,
    separator: bool,
}

/// `~` and `~/x` (or `~\\x`) mean the home folder; anything else is as written.
pub fn expand_tilde(p: &str) -> PathBuf {
    let rest = if p == "~" {
        Some("")
    } else {
        p.strip_prefix("~/").or_else(|| p.strip_prefix("~\\"))
    };
    match (rest, dirs::home_dir()) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(p),
    }
}

fn plain(paths: Vec<String>, expand: &dyn Fn(&str) -> PathBuf) -> Hotlist {
    Hotlist::from_entries(
        paths
            .into_iter()
            .map(|p| HotEntry::dir(expand(&p), None))
            .collect(),
    )
}

fn folders(l: &Hotlist) -> Vec<&Path> {
    l.entries().iter().filter_map(HotEntry::path).collect()
}

/// Warn about a folder listed twice under different labels.
fn duplicate_label_warnings(items: &[HotEntry], warnings: &mut Vec<String>) {
    let mut seen_pairs: Vec<(&Path, &Path, Option<&str>)> = Vec::new();
    let mut seen: Vec<(&Path, Option<&str>)> = Vec::new();
    for e in items {
        if let HotEntry::Pair { left, right, label } = e {
            match seen_pairs
                .iter()
                .find(|(l, r, _)| *l == left.as_path() && *r == right.as_path())
            {
                Some((_, _, l)) if *l != label.as_deref() => {
                    let one = |p: &Path| {
                        let s = p.display().to_string();
                        s.chars()
                            .map(|c| if c.is_control() { ' ' } else { c })
                            .collect::<String>()
                    };
                    let shown = format!("{} ⇄ {}", one(left), one(right));
                    warnings.push(crate::tr!(
                        "favorites.toml: 같은 폴더 쌍이 다른 이름으로 또 있어 첫 항목만 씀: {shown}",
                        "favorites.toml: the pair has another label too, the first is used: {shown}"
                    ));
                }
                Some(_) => {}
                None => seen_pairs.push((left, right, label.as_deref())),
            }
            continue;
        }
        let HotEntry::Dir { path, label } = e else {
            continue;
        };
        match seen.iter().find(|(p, _)| *p == path.as_path()) {
            Some((_, l)) if *l != label.as_deref() => {
                let shown = path.display().to_string();
                warnings.push(crate::tr!(
                    "favorites.toml: 같은 폴더가 다른 이름으로 또 있어 첫 항목만 씀: {shown}",
                    "favorites.toml: the folder has another label too, the first is used: {shown}"
                ));
            }
            Some(_) => {}
            None => seen.push((path, label.as_deref())),
        }
    }
}

/// What reading `favorites.toml` gave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Loaded {
    pub list: Hotlist,
    pub warnings: Vec<String>,
    /// The file exists but could not be read or parsed: the list is empty
    /// and the next save would replace what the person wrote.
    pub broken: bool,
    /// There was no file. One that is there at the next save is not known.
    pub absent: bool,
}

/// `paths` was edited by hand: its folders and order win, the labels come
/// from `full` by path. The separators keep their place (below the same
/// folder) when `paths` only added or removed folders; when it reordered
/// them they go.
fn merge_by_paths(full: &Hotlist, by_paths: &Hotlist, warnings: &mut Vec<String>) -> Hotlist {
    let (f, b) = (folders(full), folders(by_paths));
    let common = |a: &[&Path], other: &[&Path]| -> Vec<PathBuf> {
        a.iter()
            .filter(|p| other.contains(p))
            .map(|p| p.to_path_buf())
            .collect()
    };
    let same_order = common(&f, &b) == common(&b, &f);
    warnings.push(if same_order {
        crate::i18n::t(
            "favorites.toml: paths가 entries와 달라 paths를 따름",
            "favorites.toml: paths differs from entries, so paths is used",
        )
        .into()
    } else {
        crate::i18n::t(
            "favorites.toml: paths가 entries와 달라 paths를 따름 (구분선은 없어짐)",
            "favorites.toml: paths differs from entries, so paths is used (separators are dropped)",
        )
        .into()
    });
    // each separator hangs below the nearest earlier folder that is still listed
    let mut after: Vec<PathBuf> = Vec::new();
    if same_order {
        let mut anchor: Option<&Path> = None;
        for e in full.entries() {
            match e {
                HotEntry::Dir { path, .. } if b.contains(&path.as_path()) => {
                    anchor = Some(path);
                }
                HotEntry::Separator => {
                    if let Some(a) = anchor {
                        after.push(a.to_path_buf());
                    }
                }
                // a folder that is gone, or a pair (not in `paths` at all)
                _ => {}
            }
        }
    }
    let labels = full.places();
    let mut out = Vec::new();
    for p in b {
        let label = labels
            .iter()
            .find(|(lp, _)| lp == p)
            .and_then(|(_, l)| l.as_deref());
        out.push(HotEntry::dir(p, label));
        if after.iter().any(|a| a == p) {
            out.push(HotEntry::Separator);
        }
    }
    // `paths` knows nothing of pairs (an older hdir does not write them):
    // they stay, at the end
    out.extend(
        full.entries()
            .iter()
            .filter(|e| e.pair_paths().is_some())
            .cloned(),
    );
    Hotlist::from_entries(out)
}

/// The favorites in `text`; problems become warnings (an unreadable file
/// gives an empty list, never an error).
///
/// `paths` (the list an older hdir reads, and what a person edits by hand)
/// decides which folders there are and in what order; `entries` adds the
/// labels, by path. Separators survive only when `paths` lists the same
/// folders in the same order as `entries`.
pub fn parse_favorites(text: &str) -> (Hotlist, Vec<String>) {
    let l = parse_favorites_checked(text);
    (l.list, l.warnings)
}

/// [`parse_favorites`], also saying whether the text was unreadable.
pub fn parse_favorites_checked(text: &str) -> Loaded {
    parse_favorites_at(text, &expand_tilde, usize::MAX)
}

/// The same for the file of another computer: `expand` says where `~` is, and
/// no more than the first `most` entries are looked at (each is compared with
/// those before it).
pub fn parse_favorites_at(text: &str, expand: &dyn Fn(&str) -> PathBuf, most: usize) -> Loaded {
    let mut f = match toml::from_str::<FavoritesFile>(text) {
        Ok(f) => f,
        Err(e) => {
            let msg = e.to_string();
            let first = msg.lines().next().unwrap_or("parse error").to_string();
            return Loaded {
                list: Hotlist::default(),
                warnings: vec![crate::tr!(
                    "favorites.toml 해석 실패: {first}",
                    "favorites.toml could not be read: {first}"
                )],
                broken: true,
                absent: false,
            };
        }
    };
    if let Some(paths) = &mut f.paths {
        paths.truncate(most);
    }
    if let Some(entries) = &mut f.entries {
        entries.truncate(most);
    }
    let mut warnings = Vec::new();
    let items: Option<Vec<HotEntry>> = f.entries.map(|entries| {
        entries
            .into_iter()
            .filter_map(|e| match (e.separator, e.path, e.left, e.right) {
                (true, ..) => Some(HotEntry::Separator),
                (false, Some(p), l, r) => {
                    if l.is_some() || r.is_some() {
                        warnings.push(crate::tr!(
                            "favorites.toml: path와 left/right가 함께 있는 항목은 path만 씀",
                            "favorites.toml: an entry with path and left/right uses only path"
                        ));
                    }
                    Some(HotEntry::dir(expand(&p), e.label.as_deref()))
                }
                (false, None, Some(l), Some(r)) => {
                    Some(HotEntry::pair(expand(&l), expand(&r), e.label.as_deref()))
                }
                (false, None, Some(_), None) | (false, None, None, Some(_)) => {
                    warnings.push(crate::tr!(
                        "favorites.toml: left·right 중 하나만 있는 항목은 건너뜀",
                        "favorites.toml: an entry with only one of left/right is skipped"
                    ));
                    None
                }
                (false, None, None, None) => {
                    warnings.push(crate::tr!(
                        "favorites.toml: 경로 없는 항목은 건너뜀",
                        "favorites.toml: an entry without a path is skipped"
                    ));
                    None
                }
            })
            .collect()
    });
    let list = match (f.paths, items) {
        (None, None) => Hotlist::default(),
        (Some(paths), None) => plain(paths, expand),
        (None, Some(items)) => {
            duplicate_label_warnings(&items, &mut warnings);
            Hotlist::from_entries(items)
        }
        (Some(paths), Some(items)) => {
            duplicate_label_warnings(&items, &mut warnings);
            let full = Hotlist::from_entries(items);
            let by_paths = plain(paths, expand);
            if folders(&full) == folders(&by_paths) {
                full
            } else {
                merge_by_paths(&full, &by_paths, &mut warnings)
            }
        }
    };
    Loaded {
        list,
        warnings,
        broken: false,
        absent: false,
    }
}

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

/// The file text for `list`, and how many folders were left out because
/// their path is not valid UTF-8 (TOML cannot hold it; one such folder must
/// not keep the others from being saved).
pub fn favorites_toml(list: &Hotlist) -> (String, usize) {
    let mut paths = Vec::new();
    let mut tables = String::new();
    let mut skipped = 0;
    for e in list.entries() {
        match e {
            HotEntry::Separator => tables.push_str("\n[[entries]]\nseparator = true\n"),
            HotEntry::Dir { path, label } => {
                let Some(s) = path.to_str() else {
                    skipped += 1;
                    continue;
                };
                paths.push(toml_str(s));
                tables.push_str(&format!("\n[[entries]]\npath = {}\n", toml_str(s)));
                if let Some(l) = label {
                    tables.push_str(&format!("label = {}\n", toml_str(l)));
                }
            }
            // pairs live only in `entries`: `paths` is the older hdir's list
            HotEntry::Pair { left, right, label } => {
                let (Some(l), Some(r)) = (left.to_str(), right.to_str()) else {
                    skipped += 1;
                    continue;
                };
                tables.push_str(&format!(
                    "\n[[entries]]\nleft = {}\nright = {}\n",
                    toml_str(l),
                    toml_str(r)
                ));
                if let Some(l) = label {
                    tables.push_str(&format!("label = {}\n", toml_str(l)));
                }
            }
        }
    }
    let mut out = String::from(
        "# hdir favorites (F11)\n# `paths` decides which folders there are and their order (edit it by\n# hand if you like); `entries` adds labels, separators and left/right pairs.\npaths = [\n",
    );
    for p in paths {
        out.push_str(&format!("  {p},\n"));
    }
    out.push_str("]\n");
    out.push_str(&tables);
    (out, skipped)
}

/// Read `<dir>/favorites.toml`. No file: an empty list, no warning.
pub fn load_favorites(dir: Option<&Path>) -> (Hotlist, Vec<String>) {
    let l = load_favorites_checked(dir);
    (l.list, l.warnings)
}

/// [`load_favorites`], also saying whether an existing file was unreadable.
pub fn load_favorites_checked(dir: Option<&Path>) -> Loaded {
    let Some(dir) = dir else {
        return Loaded::default();
    };
    match std::fs::read_to_string(favorites_file(dir)) {
        Ok(t) => parse_favorites_checked(&t),
        Err(e) if crate::config::no_file(&favorites_file(dir), &e) => Loaded {
            absent: true,
            ..Loaded::default()
        },
        Err(e) => Loaded {
            list: Hotlist::default(),
            warnings: vec![crate::tr!(
                "favorites.toml 읽기 실패: {e}",
                "favorites.toml could not be read: {e}"
            )],
            broken: true,
            absent: false,
        },
    }
}

/// Copy the (unreadable) `favorites.toml` to `favorites.toml.bak`, or
/// `.bak.1`, `.bak.2`... when that name is taken; never replaces a file.
/// Returns the copy's path. Blocking: run off the UI thread.
pub fn backup_broken(dir: &Path) -> Result<PathBuf, String> {
    backup_named(dir, "favorites.toml")
}

/// [`backup_broken`] for any file of the config folder (`visits.toml`...).
pub(crate) fn backup_named(dir: &Path, file: &str) -> Result<PathBuf, String> {
    use std::io::{Read, Write};
    // one handle: the copy gets the access of the very file it is of
    let dir = crate::config::real_dir(dir)?;
    let from = crate::config::real_config_path(&dir.join(file))?;
    let mut src = std::fs::File::open(&from).map_err(|e| e.to_string())?;
    let meta = src.metadata().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    src.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    for n in 0..1000 {
        let name = if n == 0 {
            format!("{file}.bak")
        } else {
            format!("{file}.bak.{n}")
        };
        let to = dir.join(name);
        match crate::platform::create_private_file(&to) {
            Ok(mut f) => {
                let written = crate::platform::keep_rules(&to, &from)
                    .and_then(|()| f.write_all(&bytes))
                    .and_then(|()| crate::platform::same_access(&f, &meta))
                    .and_then(|()| f.sync_all());
                drop(f);
                return match written {
                    Ok(()) => Ok(to),
                    Err(e) => {
                        // half a copy is none
                        let _ = std::fs::remove_file(&to);
                        Err(e.to_string())
                    }
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err(crate::i18n::t("백업 이름이 모두 사용 중", "All backup names are taken").into())
}

/// For an hdir that found no `favorites.toml`: whether the one that is there
/// now is what it wrote itself (`known`). Any other (its drive came back) is
/// copied aside, and is `known` then. Blocking.
pub fn keep_unknown(dir: &Path, known: &mut Option<Vec<u8>>) -> Result<Option<PathBuf>, String> {
    let now = match std::fs::read(favorites_file(dir)) {
        Ok(bytes) => bytes,
        Err(e) if crate::config::no_file(&favorites_file(dir), &e) => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if known.as_ref() == Some(&now) {
        return Ok(None);
    }
    let to = backup_broken(dir)?;
    *known = Some(now);
    Ok(Some(to))
}

/// Write the list to `<dir>/favorites.toml` (creating `dir`), replacing the
/// file atomically (a temporary file with its own name, then a rename, so
/// two running hdir never leave a half-written file). `Ok(n)`: `n` folders
/// were left out (see [`favorites_toml`]). The only errors are IO errors,
/// worth a retry. Blocking: run off the UI thread.
pub fn save_favorites(dir: &Path, list: &Hotlist) -> Result<usize, String> {
    let (text, skipped) = favorites_toml(list);
    crate::config::make_dir(dir)?;
    crate::config::write_through(&favorites_file(dir), &text)?;
    Ok(skipped)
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

    #[test]
    fn a_path_follows_a_move_by_whole_names_only() {
        let moves = [(PathBuf::from("/x/adir"), PathBuf::from("/x/새 '곳'"))];
        let follow = Follow::new(&moves);
        for (from, to) in [
            ("/x/adir", "/x/새 '곳'"),
            ("/x/adir/한 글", "/x/새 '곳'/한 글"),
            ("/x/adir-2", "/x/adir-2"),
            ("/x", "/x"),
        ] {
            let mut p = PathBuf::from(from);
            follow.path(&mut p);
            assert_eq!(p, Path::new(to), "{from}");
        }
    }

    fn under(folders: &[&str]) -> Under {
        ruled(folders, false, NameRule::EXACT)
    }

    fn ruled(folders: &[&str], windows: bool, names: NameRule) -> Under {
        let folders: Vec<PathBuf> = folders.iter().map(PathBuf::from).collect();
        Under::with_rule(&folders, windows, names)
    }

    #[test]
    fn a_deleted_folder_is_matched_as_the_marks_match_names() {
        use unicode_normalization::UnicodeNormalization;
        let composed = "/u/월간 보고서";
        let decomposed: String = composed.nfd().collect();
        let mac = NameRule {
            fold_case: true,
            nfc: true,
        };
        for (folder, fav) in [(composed, decomposed.as_str()), (&decomposed, composed)] {
            let u = ruled(&[folder], false, mac);
            assert!(u.holds(Path::new(&format!("{fav}/x"))), "{folder:?}");
            assert!(!under(&[folder]).holds(Path::new(fav)));
        }
        assert!(ruled(&["/A/B"], false, mac).holds(Path::new("/a/b/c")));
        assert!(!ruled(&["/A/B"], false, mac).holds(Path::new("/a/bc")));
        let windows = NameRule {
            fold_case: true,
            nfc: false,
        };
        let u = ruled(&[r"C:\Work\Dir"], true, windows);
        for p in [r"c:\work\dir", "c:/WORK/dir/sub"] {
            assert!(u.holds(Path::new(p)), "{p}");
        }
        assert!(!u.holds(Path::new(r"c:\work\dirx")));
        assert!(!u.holds(Path::new(r"c:\work")));
    }

    #[test]
    fn a_favorite_written_with_two_dots_is_left_alone() {
        let u = under(&["/a/b"]);
        for p in ["/a/b/../c", "/a/x/../b", "/a/b/c/.."] {
            assert!(!u.holds(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn only_the_very_paths_that_are_gone_are_removed() {
        let mut l = list(vec![dir("/a/X"), dir("/a/x"), dir("/a/X/sub")]);
        assert!(l.remove_paths(&[PathBuf::from("/a/X")]));
        assert_eq!(paths(&l), ["/a/x", "/a/X/sub"]);
    }

    #[test]
    fn a_favorite_is_in_a_deleted_folder_by_whole_names_only() {
        let u = under(&["/a/b", "/x/새 '곳'"]);
        for p in [
            "/a/b",
            "/a/b/",
            "/a/b/c",
            "/a/b/c/한 글",
            "/x/새 '곳'/\"q\"",
        ] {
            assert!(u.holds(Path::new(p)), "{p}");
        }
        for p in ["/a/bc", "/a/b-2/c", "/a", "/", "/a/B", "/z/a/b"] {
            assert!(!u.holds(Path::new(p)), "{p}");
        }
        assert!(under(&["/a/b/"]).holds(Path::new("/a/b")));
        assert!(!under(&[]).holds(Path::new("/a")));
    }

    #[cfg(windows)]
    #[test]
    fn a_verbatim_spelling_is_the_same_folder() {
        // (as the app builds it: with the rule of this system)
        let under = |folder: &str| Under::new(&[PathBuf::from(folder)]);
        assert!(under(r"\\?\C:\a").holds(Path::new(r"C:\a\b")));
        assert!(under(r"C:\a").holds(Path::new(r"\\?\C:\a\b")));
    }

    #[test]
    fn removing_what_is_in_a_folder_takes_pairs_with_one_side_in_it() {
        let mut l = list(vec![
            dir("/a/b"),
            HotEntry::Separator,
            HotEntry::pair("/q", "/a/b/c", None),
            HotEntry::Separator,
            dir("/a/bc"),
            HotEntry::pair("/q", "/r", None),
        ]);
        let u = under(&["/a/b"]);
        assert_eq!(
            l.paths_within(&u),
            ["/a/b", "/a/b/c"].map(PathBuf::from).to_vec()
        );
        let sides: Vec<&Path> = l.entries_within(&u).iter().map(|x| x.1).collect();
        assert_eq!(sides, [Path::new("/a/b"), Path::new("/a/b/c")]);
        assert!(l.marks().contains(Path::new("/a/b")));
        assert!(l.remove_paths(&["/a/b", "/a/b/c"].map(PathBuf::from)));
        assert_eq!(paths(&l), ["/a/bc", "/q+/r"]);
        assert!(!l.marks().contains(Path::new("/a/b")), "the marks follow");
        assert!(
            !l.remove_paths(&[PathBuf::from("/a/b")]),
            "nothing left there"
        );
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
                HotEntry::Pair { left, right, .. } => {
                    format!("{}+{}", left.display(), right.display())
                }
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
        let text = favorites_toml(&l).0;
        let (back, w) = parse_favorites(&text);
        assert!(w.is_empty(), "{w:?}\n{text}");
        assert_eq!(back, l, "{text}");
    }

    #[test]
    fn the_file_still_has_paths_for_an_older_hdir() {
        let l = list(vec![labeled("/a", "A"), HotEntry::Separator, dir("/b")]);
        let text = favorites_toml(&l).0;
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
    fn unknown_fields_and_pathless_entries_are_tolerated() {
        let text = "paths = [\"/new\"]\nfuture = 3\n\n[[entries]]\npath = \"/new\"\nlabel = \"N\"\ncolor = \"red\"\n\n[[entries]]\nseparator = true\nnote = 1\n\n[[entries]]\nlabel = \"no path\"\n";
        let (l, w) = parse_favorites(text);
        assert_eq!(
            l.entries(),
            [labeled("/new", "N")],
            "a trailing separator is tidied away"
        );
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
        assert_eq!(l.insert_separator_after(2), None, "not past the last one");
        assert_eq!(paths(&l), ["/a", "-", "/b"]);
        assert!(l.remove(1).is_some());
        assert_eq!(paths(&l), ["/a", "/b"]);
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
    fn a_non_utf8_path_is_skipped_when_saving_and_counted() {
        use std::os::unix::ffi::OsStrExt;
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/x\xff"));
        let l = list(vec![dir("/ok"), HotEntry::dir(bad, None), dir("/ok2")]);
        let (text, skipped) = favorites_toml(&l);
        assert_eq!(skipped, 1);
        let (back, w) = parse_favorites(&text);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(paths(&back), ["/ok", "/ok2"]);
        let t = tempfile::tempdir().unwrap();
        assert_eq!(save_favorites(t.path(), &l), Ok(1), "the rest is saved");
        assert_eq!(load_favorites(Some(t.path())).0, back);
    }

    #[test]
    fn separators_never_lead_trail_or_double_up() {
        let l = list(vec![
            HotEntry::Separator,
            HotEntry::Separator,
            dir("/a"),
            HotEntry::Separator,
            HotEntry::Separator,
            dir("/b"),
            HotEntry::Separator,
        ]);
        assert_eq!(paths(&l), ["/a", "-", "/b"], "tidied on load");
        // delete: removing the folder between two separators joins them
        let mut l = list(vec![
            dir("/a"),
            HotEntry::Separator,
            dir("/b"),
            HotEntry::Separator,
            dir("/c"),
        ]);
        l.remove(2);
        assert_eq!(paths(&l), ["/a", "-", "/c"]);
        l.remove(0);
        assert_eq!(paths(&l), ["/c"], "a leading separator goes");
        // move: a folder passing the only separator leaves it at the edge
        let mut l = list(vec![dir("/a"), HotEntry::Separator, dir("/b")]);
        assert_eq!(l.move_by(0, 1), Some(0), "the index follows the folder");
        assert_eq!(paths(&l), ["/a", "/b"]);
        let mut l = list(vec![dir("/a"), dir("/b"), HotEntry::Separator, dir("/c")]);
        assert_eq!(l.move_by(2, -1), Some(1));
        assert_eq!(paths(&l), ["/a", "-", "/b", "/c"]);
        assert_eq!(l.move_by(1, -1), Some(0), "moving a separator to the top");
        assert_eq!(paths(&l), ["/a", "/b", "/c"], "removes it");
    }

    fn file(paths: &[&str], entries: &[&str]) -> String {
        let p: Vec<String> = paths.iter().map(|p| format!("{p:?}")).collect();
        let mut t = format!("paths = [{}]\n", p.join(", "));
        for e in entries {
            t.push_str(&format!("\n[[entries]]\n{e}\n"));
        }
        t
    }

    #[test]
    fn a_hand_edited_paths_decides_membership_and_order() {
        let entries = [
            "path = \"/a\"\nlabel = \"A\"",
            "separator = true",
            "path = \"/b\"\nlabel = \"B\"",
            "path = \"/c\"",
        ];
        // an extra folder: kept, labels by path, the separator stays where
        // it was between the same folders, a notice
        let (l, w) = parse_favorites(&file(&["/a", "/b", "/c", "/new"], &entries));
        assert_eq!(
            l.entries(),
            [
                labeled("/a", "A"),
                HotEntry::Separator,
                labeled("/b", "B"),
                dir("/c"),
                dir("/new")
            ]
        );
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("paths"), "{w:?}");
        // a removed folder: gone for good
        let (l, w) = parse_favorites(&file(&["/a", "/c"], &entries));
        assert_eq!(
            l.entries(),
            [labeled("/a", "A"), HotEntry::Separator, dir("/c")]
        );
        assert_eq!(w.len(), 1);
        // the folder before the separator removed: it moves to the next
        let (l, _) = parse_favorites(&file(&["/b", "/c"], &entries));
        assert_eq!(
            l.entries(),
            [labeled("/b", "B"), dir("/c")],
            "leading one goes"
        );
        // reordered by hand: the separators go
        let (l, w) = parse_favorites(&file(&["/c", "/b", "/a"], &entries));
        assert_eq!(
            l.entries(),
            [dir("/c"), labeled("/b", "B"), labeled("/a", "A")]
        );
        assert_eq!(w.len(), 1);
        // agreeing: the separators stay and there is no notice
        let (l, w) = parse_favorites(&file(&["/a", "/b", "/c"], &entries));
        assert_eq!(
            l.entries(),
            [
                labeled("/a", "A"),
                HotEntry::Separator,
                labeled("/b", "B"),
                dir("/c")
            ]
        );
        assert!(w.is_empty(), "{w:?}");
        // an empty paths on purpose empties the list; no paths at all means
        // "entries only"
        let (l, _) = parse_favorites(&file(&[], &entries));
        assert!(l.is_empty());
        let (l, w) = parse_favorites(&entries.iter().fold(String::new(), |mut t, e| {
            t.push_str(&format!("[[entries]]\n{e}\n"));
            t
        }));
        assert_eq!(l.len(), 4);
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn a_duplicate_path_with_another_label_is_reported() {
        let (l, w) = parse_favorites(
            &file(
                &[],
                &[
                    "path = \"/a\"\nlabel = \"first\"",
                    "path = \"/a\"\nlabel = \"second\"",
                ],
            )
            .replace("paths = []\n", ""),
        );
        assert_eq!(l.entries(), [labeled("/a", "first")]);
        assert_eq!(w.len(), 1, "{w:?}");
        let (_, w) = parse_favorites(
            &file(
                &[],
                &[
                    "path = \"/a\"\nlabel = \"x\"",
                    "path = \"/a\"\nlabel = \"x\"",
                ],
            )
            .replace("paths = []\n", ""),
        );
        assert!(w.is_empty(), "the same label is no news: {w:?}");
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

    #[test]
    fn a_leading_tilde_in_hand_edited_paths_means_home() {
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let text = file(
            &["~", "~/문서 a", "/abs"],
            &["path = \"~/문서 a\"\nlabel = \"L\""],
        );
        let (l, _) = parse_favorites(&text);
        assert_eq!(
            paths(&l),
            [
                home.display().to_string(),
                home.join("문서 a").display().to_string(),
                "/abs".to_string()
            ]
        );
        assert_eq!(
            l.entries()[1].label(),
            Some("L"),
            "entries match after expanding"
        );
        let (l, _) = parse_favorites("[[entries]]\npath = \"~/x\"\n");
        assert_eq!(l.entries()[0].path(), Some(home.join("x").as_path()));
        // `~name` is not home
        let (l, _) = parse_favorites("paths = [\"~other/x\"]\n");
        assert_eq!(paths(&l), ["~other/x"]);
    }

    #[test]
    fn a_broken_file_is_kept_aside_under_a_name_that_is_free() {
        let t = tempfile::tempdir().unwrap();
        let f = favorites_file(t.path());
        assert!(backup_broken(t.path()).is_err(), "nothing to keep");
        std::fs::write(&f, "paths = [ not toml").unwrap();
        let b1 = backup_broken(t.path()).unwrap();
        assert_eq!(b1.file_name().unwrap(), "favorites.toml.bak");
        std::fs::write(&f, "second \u{ff}\n").unwrap();
        let b2 = backup_broken(t.path()).unwrap();
        assert_eq!(b2.file_name().unwrap(), "favorites.toml.bak.1");
        assert_eq!(std::fs::read(&b1).unwrap(), b"paths = [ not toml");
        assert_eq!(std::fs::read_to_string(&b2).unwrap(), "second \u{ff}\n");
        assert!(f.exists(), "a copy: the file itself stays");
    }

    #[test]
    fn loading_says_whether_the_file_was_unreadable() {
        let t = tempfile::tempdir().unwrap();
        assert!(!load_favorites_checked(Some(t.path())).broken, "no file");
        std::fs::write(favorites_file(t.path()), "paths = [\"/a\"]\n").unwrap();
        assert!(!load_favorites_checked(Some(t.path())).broken);
        std::fs::write(favorites_file(t.path()), "paths = [").unwrap();
        let l = load_favorites_checked(Some(t.path()));
        assert!(l.broken && l.list.is_empty() && l.warnings.len() == 1);
    }

    // ---- HDIR-161: left + right pairs ----

    fn pair(l: &str, r: &str) -> HotEntry {
        HotEntry::pair(l, r, None)
    }

    #[test]
    fn a_pair_is_added_once_and_never_collides_with_a_folder() {
        let mut l = list(vec![dir("/a")]);
        assert!(l.add_pair(Path::new("/a"), Path::new("/b"), None));
        assert!(!l.add_pair(Path::new("/a"), Path::new("/b"), Some("again")));
        assert!(
            l.add_pair(Path::new("/b"), Path::new("/a"), None),
            "swapped sides are another pair"
        );
        assert!(l.add(Path::new("/b"), None), "a folder is not a pair");
        assert_eq!(l.len(), 4);
        assert!(l.contains_pair(Path::new("/a"), Path::new("/b")));
        assert!(l.contains(Path::new("/b")), "the folder /b is not the pair");
        let l = list(vec![pair("/a", "/b"), pair("/a", "/b"), dir("/a")]);
        assert_eq!(paths(&l), ["/a+/b", "/a"], "doubles are dropped on load");
    }

    #[test]
    fn pairs_take_quick_numbers_and_labels_like_folders() {
        let mut l = list(vec![dir("/a"), HotEntry::Separator, pair("/b", "/c")]);
        assert_eq!(l.number_of(2), Some(2));
        assert_eq!(l.numbered_entry(2), Some(&pair("/b", "/c")));
        assert_eq!(l.numbered(2), None, "not a plain folder");
        assert!(l.set_label(2, Some(" 작업\n쌍 ")));
        assert_eq!(l.entries()[2], HotEntry::pair("/b", "/c", Some("작업 쌍")));
        assert_eq!(l.entries()[2].label(), Some("작업 쌍"));
        assert!(l.set_label(2, None));
        assert_eq!(l.position_of(&pair("/b", "/c")), Some(2));
        assert_eq!(l.position_of(&pair("/c", "/b")), None);
        assert_eq!(l.position_of(&dir("/b")), None);
        assert_eq!(l.places().len(), 1, "the tree list has folders only");
        assert_eq!(l.move_by(2, -1), Some(1));
        assert_eq!(paths(&l), ["/a", "/b+/c"], "the separator went to the edge");
    }

    #[test]
    fn pairs_round_trip_and_stay_out_of_paths() {
        let l = list(vec![
            dir("/a"),
            HotEntry::pair("/홈/내 문서", "/srv/a \"q\" b", Some("쌍 \"1\"")),
            HotEntry::Separator,
            pair("C:\\Users\\me", "/줄\n바꿈"),
            dir("/z"),
        ]);
        let text = favorites_toml(&l).0;
        let (back, w) = parse_favorites(&text);
        assert!(w.is_empty(), "{w:?}\n{text}");
        assert_eq!(back, l, "{text}");
        let old: toml::Table = toml::from_str(&text).unwrap();
        let old_paths: Vec<&str> = old["paths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(old_paths, ["/a", "/z"], "an older hdir sees folders only");
        // `entries` carries the pair; an older hdir ignores the unknown
        // fields of such an entry (see the compatibility test below)
        assert!(text.contains("left = ") && text.contains("right = "));
    }

    /// The file shape the previous release reads (copied from it).
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct OldFavoritesFile {
        paths: Option<Vec<String>>,
        entries: Option<Vec<OldEntryFile>>,
    }

    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct OldEntryFile {
        path: Option<String>,
        label: Option<String>,
        separator: bool,
    }

    #[test]
    fn the_file_with_pairs_still_parses_in_the_previous_shape() {
        let l = list(vec![
            labeled("/a", "A"),
            HotEntry::pair("/l", "/r", Some("쌍")),
            HotEntry::Separator,
            dir("/b"),
        ]);
        let text = favorites_toml(&l).0;
        let old: OldFavoritesFile = toml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
        assert_eq!(old.paths.unwrap(), ["/a", "/b"], "folders intact");
        let entries = old.entries.unwrap();
        assert_eq!(entries.len(), 4);
        let with_path: Vec<_> = entries.iter().filter_map(|e| e.path.as_deref()).collect();
        assert_eq!(with_path, ["/a", "/b"]);
        // the pair is an entry without a path there (it is skipped, with a notice)
        assert!(entries[1].path.is_none() && !entries[1].separator);
        assert_eq!(entries[1].label.as_deref(), Some("쌍"));
    }

    #[test]
    fn a_pair_does_not_turn_into_a_separator_when_paths_is_edited() {
        let entries = [
            "path = \"/a\"",
            "left = \"/l\"\nright = \"/r\"",
            "path = \"/b\"",
        ];
        let (l, w) = parse_favorites(&file(&["/a", "/b", "/new"], &entries));
        assert_eq!(
            l.entries(),
            [dir("/a"), dir("/b"), dir("/new"), pair("/l", "/r")],
            "no separator appears"
        );
        assert_eq!(w.len(), 1, "{w:?}");
    }

    #[test]
    fn a_path_with_left_and_right_and_two_labels_for_one_pair_are_reported() {
        let (l, w) = parse_favorites("[[entries]]\npath = \"/a\"\nleft = \"/l\"\nright = \"/r\"\n");
        assert_eq!(l.entries(), [dir("/a")]);
        assert_eq!(w.len(), 1, "{w:?}");
        let (l, w) = parse_favorites(
            "[[entries]]\nleft = \"/l\"\nright = \"/r\"\nlabel = \"1\"\n\n[[entries]]\nleft = \"/l\"\nright = \"/r\"\nlabel = \"2\"\n",
        );
        assert_eq!(l.entries(), [HotEntry::pair("/l", "/r", Some("1"))]);
        assert_eq!(w.len(), 1, "{w:?}");
        let (_, w) = parse_favorites(
            "[[entries]]\nleft = \"/l\"\nright = \"/r\"\n\n[[entries]]\nleft = \"/l\"\nright = \"/r\"\n",
        );
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn pairs_do_not_make_paths_look_edited() {
        let text = file(
            &["/a"],
            &[
                "path = \"/a\"",
                "left = \"/l\"\nright = \"/r\"\nlabel = \"P\"",
            ],
        );
        let (l, w) = parse_favorites(&text);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(
            l.entries(),
            [dir("/a"), HotEntry::pair("/l", "/r", Some("P"))]
        );
        // only pairs, empty paths
        let text = file(&[], &["left = \"/l\"\nright = \"/r\""]);
        let (l, w) = parse_favorites(&text);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(l.entries(), [pair("/l", "/r")]);
    }

    #[test]
    fn a_hand_edited_paths_keeps_the_pairs_at_the_end() {
        let entries = [
            "left = \"/l\"\nright = \"/r\"",
            "path = \"/a\"\nlabel = \"A\"",
            "path = \"/b\"",
        ];
        let (l, w) = parse_favorites(&file(&["/b", "/a", "/new"], &entries));
        assert_eq!(
            l.entries(),
            [dir("/b"), labeled("/a", "A"), dir("/new"), pair("/l", "/r")]
        );
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].contains("paths"), "{w:?}");
    }

    #[test]
    fn a_half_pair_is_skipped_with_a_warning() {
        let (l, w) = parse_favorites("[[entries]]\nleft = \"/l\"\n\n[[entries]]\npath = \"/a\"\n");
        assert_eq!(l.entries(), [dir("/a")]);
        assert_eq!(w.len(), 1, "{w:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_pair_with_a_non_utf8_side_is_skipped_when_saving() {
        use std::os::unix::ffi::OsStrExt;
        let bad = PathBuf::from(std::ffi::OsStr::from_bytes(b"/x\xff"));
        let l = list(vec![
            pair("/a", "/b"),
            HotEntry::pair("/ok", bad.clone(), None),
            HotEntry::pair(bad, "/ok", None),
            dir("/z"),
        ]);
        let (text, skipped) = favorites_toml(&l);
        assert_eq!(skipped, 2);
        let (back, w) = parse_favorites(&text);
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(paths(&back), ["/a+/b", "/z"]);
    }

    #[test]
    fn a_pair_saves_and_loads_through_the_config_dir() {
        let t = tempfile::tempdir().unwrap();
        let l = list(vec![HotEntry::pair(
            "/srv/공유 폴더",
            "/tmp/o'k",
            Some("공유"),
        )]);
        save_favorites(t.path(), &l).unwrap();
        assert_eq!(load_favorites(Some(t.path())), (l, Vec::new()));
    }

    #[test]
    fn the_duplicate_pair_warning_is_one_line() {
        let (_, w) = parse_favorites(
            "[[entries]]\nleft = \"/l\\n/x\"\nright = \"/r\"\nlabel = \"1\"\n\n[[entries]]\nleft = \"/l\\n/x\"\nright = \"/r\"\nlabel = \"2\"\n",
        );
        assert!(w.len() == 1 && !w[0].contains('\n'), "{w:?}");
    }

    #[test]
    fn marks_are_built_once_until_the_favorites_change() {
        let has = |l: &Hotlist, p: &str| l.marks().contains(Path::new(p));
        let mut l = Hotlist::from_entries(vec![HotEntry::dir("/a", None)]);
        let first = l.marks();
        assert!(std::sync::Arc::ptr_eq(&first, &l.marks()));
        assert!(has(&l, "/a"));
        // a label and a separator do not change which folders there are
        l.set_label(0, Some("x"));
        assert!(std::sync::Arc::ptr_eq(&first, &l.marks()));
        assert!(l.add(Path::new("/b"), None) && has(&l, "/b"));
        assert!(l.add_pair(Path::new("/c"), Path::new("/d"), None));
        assert!(has(&l, "/c") && has(&l, "/d"));
        l.remove(0);
        assert!(!has(&l, "/a") && has(&l, "/b"));
        // the cache is no part of what makes two lists equal
        let fresh = Hotlist::from_entries(l.entries().to_vec());
        assert_eq!(fresh, l);
    }
}

/// A dotfiles folder: the links stay, and what they lead to is replaced.
#[cfg(all(test, unix))]
#[test]
fn saves_keep_links_and_copies_keep_permissions() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let t = tempfile::tempdir().unwrap();
    let (dir, dots) = (t.path().join("cfg"), t.path().join("dot 파일's"));
    std::fs::create_dir(&dir).unwrap();
    std::fs::create_dir(&dots).unwrap();
    let names = ["favorites.toml", "visits.toml", "last-place.toml"];
    for name in names {
        std::fs::write(dots.join(name), "").unwrap();
        let mode = std::fs::Permissions::from_mode(0o640);
        std::fs::set_permissions(dots.join(name), mode).unwrap();
        symlink(Path::new("../dot 파일's").join(name), dir.join(name)).unwrap();
    }
    save_favorites(&dir, &Hotlist::default()).unwrap();
    crate::frecency::save(&dir, &Default::default()).unwrap();
    let place = crate::restore::Saved {
        panels: [None, None],
        active: 0,
        window: None,
    };
    crate::restore::save(&dir, &place).unwrap();
    for name in names {
        assert!(dir.join(name).is_symlink(), "{name}");
        assert_ne!(std::fs::read(dots.join(name)).unwrap(), b"", "{name}");
        let copy = backup_named(&dir, name).unwrap();
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&copy), mode(&dots.join(name))), (0o640, 0o640));
        assert_eq!(copy.parent(), Some(dir.as_path()));
    }
    assert_eq!(std::fs::read_dir(&dots).unwrap().count(), names.len());
    // what a save that was cut short left there goes at a later start
    symlink("place", dots.join("again")).unwrap();
    std::fs::rename(dots.join("last-place.toml"), dots.join("place")).unwrap();
    std::fs::remove_file(dir.join("last-place.toml")).unwrap();
    symlink(dots.join("again"), dir.join("last-place.toml")).unwrap();
    let left = crate::fs_ops::temp_sibling(&dots.join("place"));
    let other = crate::fs_ops::temp_sibling(&dots.join("notes"));
    for file in [&left, &other] {
        std::fs::write(file, "").unwrap();
    }
    let day = std::time::Duration::from_secs(2 * 24 * 3600);
    crate::restore::sweep_stale(&dir, std::time::SystemTime::now() + day);
    assert!(!left.exists() && other.exists() && dots.join("place").exists());
}
