//! Directory tree view (Mdir's MCD): the folders around the active panel's
//! folder, expanded along its path, to pick a folder to go to.
//!
//! Pure state: listings arrive through [`TreeView::loaded`] (read on a
//! worker by the app), so nothing here touches the filesystem.

use crate::pwalk::{allowed_devices, may_enter};
use crate::spots;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::favmark::MARK;

mod boxes;
pub use boxes::Part;

/// One subfolder in a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sub {
    pub name: String,
    pub path: PathBuf,
    /// A link to a folder: shown, never expanded (no loops), unless it is on
    /// the path of the folder the tree started on.
    pub link: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Children {
    Loading,
    Ready(Vec<Sub>),
    Failed(String),
}

/// What a row shows besides its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKind {
    Folder {
        expanded: bool,
        link: bool,
        /// Open, listed, and nothing in it: there is nothing to close.
        empty: bool,
    },
    /// Placeholder under an expanded folder still being read.
    Loading,
    /// Placeholder under an expanded folder that could not be read.
    Error(String),
    /// A section title above the tree (`★ 즐겨찾기`, or empty for a gap).
    Heading(String),
    /// A favorite or recent folder, `name` as shown.
    Place,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub kind: RowKind,
    /// A place row whose `name` is `label  path` (a favorite with a label).
    pub labeled: bool,
    /// For each level above and this one: is it the last child there?
    /// (Draws `│`, `├─`, `└─`.)
    pub lasts: Vec<bool>,
}

/// Test seam: how much work the search did.
#[derive(Debug, Clone, Default)]
struct SearchCounts {
    /// Passes over the rows to find matches.
    scans: std::cell::Cell<usize>,
    /// Names compared with the query.
    folds: std::cell::Cell<usize>,
    /// Rows built for the list of matches beside the tree.
    hits: std::cell::Cell<usize>,
}

/// Where a search began, by identity (rows move while a walk adds them).
#[derive(Debug, Clone)]
enum Origin {
    Place(usize),
    Folder(PathBuf),
}

/// The folder search (`/`): a query, and the rows it matches.
#[derive(Debug, Clone)]
struct Search {
    query: String,
    /// The caret, as a char index.
    caret: usize,
    /// The query as compared (composed, lowercase).
    folded: String,
    origin: Origin,
    origin_scroll: usize,
    /// Indexes of the matching rows, as of the last update.
    matches: Vec<usize>,
    /// Whole-disk scope: the matches found so far, in the order found, and
    /// the one the cursor is on.
    found: Vec<PathBuf>,
    current: Option<usize>,
    /// The folders this search opened (to show a match): Esc closes just
    /// those. A folder something else opens or reads later is not here.
    opened: HashSet<PathBuf>,
    /// Folders re-read because a match was missing from their listing.
    reread: HashSet<PathBuf>,
    /// Which names match the query (a name is compared once).
    cache: HashMap<String, bool>,
    /// A fuzzy search: the query as parsed, and the score (or none) of each
    /// candidate (a path is scored once).
    fq: crate::fuzzy::Query,
    fcache: HashMap<String, Option<u32>>,
    /// A fuzzy whole-disk search: the score and length of each of `found`
    /// (best first), the path the cursor is on, and whether the cursor
    /// landed on the first results already.
    ranks: Vec<(u32, usize)>,
    cur_path: Option<PathBuf>,
    landed: bool,
    /// The `rev` the matches were made for.
    matches_rev: Option<u64>,
    /// The list of matches beside the tree: its first row, and how many
    /// rows it showed last (what a page is).
    list_scroll: usize,
    list_h: usize,
}

#[derive(Debug, Clone)]
pub struct TreeView {
    pub root: PathBuf,
    /// The folder the panel was in.
    pub start: PathBuf,
    expanded: HashSet<PathBuf>,
    children: HashMap<PathBuf, Children>,
    /// The folder under the cursor (stays on it while rows change).
    cursor: PathBuf,
    /// Favorites and recent folders: rows shown above the tree.
    places: Vec<Row>,
    /// The keys named in the headings of the favorites and recent folders.
    place_keys: [Option<String>; 2],
    /// How many of them are favorites, and how many recent.
    place_counts: [usize; 2],
    /// The cursor is on `places[i]` instead of in the tree.
    on_place: Option<usize>,
    /// The row the cursor was on last in each of the two lists.
    kept: [usize; 2],
    place_scroll: [usize; 2],
    /// They have boxes of their own, as last drawn: the arrows stay out of
    /// the tree there, and out of them here.
    boxed: bool,
    /// The `rev` that is on the screen.
    drawn_rev: Option<u64>,
    /// Places shown in the tree: like the start, on the way to them a link
    /// opens and a hidden folder is listed.
    ways: Vec<PathBuf>,
    /// Folders opened only by passive hover-sync from Favorites/Recent: closed
    /// again when the cursor moves on, promoted on Tab/→/Enter.
    preview_opened: HashSet<PathBuf>,
    /// Paths added to `ways` only by passive hover-sync.
    preview_ways: Vec<PathBuf>,
    pub scroll: usize,
    /// The favorite folders, to mark them (set before drawing).
    pub favorites: std::sync::Arc<crate::favmark::FavMarks>,
    /// Folders the user closed while an expand-all walk ran: what the walk
    /// reads at or under them is dropped. `None` when no walk runs.
    walk_skip: Option<HashSet<PathBuf>>,
    search: Option<Search>,
    scope: Scope,
    /// Fuzzy matching instead of a part of the name (for this view).
    fuzzy: bool,
    counts: SearchCounts,
    /// Counts the changes of the rows (a search keeps its matches per one).
    rev: std::cell::Cell<u64>,
    /// Folders the tree must read (see [`TreeView::take_reads`]).
    reads: Vec<PathBuf>,
    /// [`TreeView::rows`], kept until the tree changes (cursor moves and
    /// redraws reuse it).
    cache: std::cell::RefCell<Option<std::sync::Arc<Vec<Row>>>>,
    /// Test seam: how many times the rows were built.
    builds: std::cell::Cell<usize>,
    /// The server the folders are on; `None`: this computer. Its paths are
    /// none of Win32, whatever a name in them is.
    server: Option<String>,
}

/// A listing a walk read: the folder and its subfolders (or why not).
pub type Listing = (PathBuf, Result<Vec<Sub>, String>);

/// The row of the folder `path`, or of the deepest shown folder above it.
fn folder_index(rows: &[Row], path: &Path, server: bool) -> Option<usize> {
    let folder = |r: &Row| matches!(r.kind, RowKind::Folder { .. });
    rows.iter()
        .position(|r| r.path == path && folder(r))
        .or_else(|| {
            // one pass: each row's depth among the cursor's ancestors
            let depth: HashMap<PathBuf, usize> = chain(path, server)
                .into_iter()
                .enumerate()
                .map(|(d, p)| (p, d))
                .collect();
            rows.iter()
                .enumerate()
                .filter(|(_, r)| folder(r))
                .filter_map(|(i, r)| depth.get(&r.path).map(|d| (*d, i)))
                .max()
                .map(|(_, i)| i)
        })
}

/// `path` and its ancestors, each as the tree keys its folders (the spelling
/// of [`crate::platform::exact`]: `\\?\` only where a name needs it; a path
/// of a server as it is).
fn ancestors_exact(path: &Path, server: bool) -> Vec<PathBuf> {
    let spelled = |p: &Path| match server {
        true => p.to_path_buf(),
        false => crate::platform::exact(p),
    };
    path.ancestors().map(spelled).collect()
}

/// `path` and its ancestors, root first.
fn chain(path: &Path, server: bool) -> Vec<PathBuf> {
    let mut v = ancestors_exact(path, server);
    v.reverse();
    v
}

impl TreeView {
    /// A tree whose root is `start`'s filesystem root, expanded down to
    /// `start`. [`TreeView::wanted`] lists the folders to read.
    pub fn new(start: &Path) -> Self {
        Self::of(start, None)
    }

    /// [`TreeView::new`] for the folder `start` of the server `name`.
    pub fn on_server(start: &Path, name: &str) -> Self {
        Self::of(start, Some(crate::search_view::clean(name)))
    }

    fn of(start: &Path, server: Option<String>) -> Self {
        let ch = chain(start, server.is_some());
        let root = ch.first().cloned().unwrap_or_else(|| start.to_path_buf());
        Self {
            root,
            start: start.to_path_buf(),
            expanded: ch.into_iter().collect(),
            children: HashMap::new(),
            cursor: start.to_path_buf(),
            places: Vec::new(),
            place_keys: [Some("F11".into()), Some("F12".into())],
            place_counts: [0; 2],
            on_place: None,
            kept: [0; 2],
            place_scroll: [0; 2],
            boxed: false,
            drawn_rev: None,
            ways: Vec::new(),
            preview_opened: HashSet::new(),
            preview_ways: Vec::new(),
            scroll: 0,
            favorites: Default::default(),
            walk_skip: None,
            search: None,
            scope: Scope::default(),
            fuzzy: false,
            counts: SearchCounts::default(),
            rev: Default::default(),
            reads: Vec::new(),
            cache: Default::default(),
            builds: Default::default(),
            server,
        }
    }

    /// Are the folders those of a server?
    pub fn is_on_server(&self) -> bool {
        self.server.is_some()
    }

    /// The folder above `path`, as the tree keys its folders.
    fn parent_of(&self, path: &Path) -> Option<PathBuf> {
        match self.is_on_server() {
            true => path.parent().map(Path::to_path_buf),
            false => crate::platform::parent_exact(path),
        }
    }

    /// The heading of the tree's box: whose folders they are.
    fn title(&self) -> String {
        let title = crate::i18n::t("디렉터리 트리", "Directory tree");
        match &self.server {
            Some(name) => format!("{title} · {name}"),
            None => title.to_string(),
        }
    }

    /// Show `favorites` (a folder and its label, if any) and `recent`
    /// folders above the tree, each list under its heading (an empty list
    /// is left out).
    pub fn set_places(&mut self, favorites: &[(PathBuf, Option<String>)], recent: &[PathBuf]) {
        let mut rows = Vec::new();
        let recent: Vec<(PathBuf, Option<String>)> =
            recent.iter().map(|p| (p.clone(), None)).collect();
        let sections = [
            (self.place_title(true), favorites),
            (self.place_title(false), &recent[..]),
        ];
        let heading = |t: &str| Row {
            path: PathBuf::new(),
            name: String::new(),
            depth: 0,
            kind: RowKind::Heading(t.to_string()),
            labeled: false,
            lasts: Vec::new(),
        };
        for (title, list) in sections {
            if list.is_empty() {
                continue;
            }
            rows.push(heading(&title));
            rows.extend(list.iter().map(|(p, label)| Row {
                path: p.clone(),
                name: match label {
                    Some(l) => format!("{l}  {}", crate::ui::tilde_path(p)),
                    None => crate::ui::tilde_path(p),
                },
                depth: 0,
                kind: RowKind::Place,
                labeled: label.is_some(),
                lasts: Vec::new(),
            }));
        }
        if !rows.is_empty() {
            rows.push(heading(""));
        }
        self.places = rows;
        self.place_counts = [favorites.len(), recent.len()];
        self.kept = [0; 2];
        self.place_scroll = [0; 2];
        self.leave_place();
        self.changed();
    }

    /// Name these keys in the headings of the two lists, also in those
    /// already shown.
    pub fn set_place_keys(&mut self, favorites: Option<String>, recent: Option<String>) {
        self.place_keys = [favorites, recent];
        let titles = [self.place_title(true), self.place_title(false)];
        for row in &mut self.places {
            if let RowKind::Heading(text) = &mut row.kind
                && !text.is_empty()
            {
                let recent = !text.starts_with(MARK);
                text.clone_from(&titles[usize::from(recent)]);
            }
        }
        self.changed();
    }

    fn place_title(&self, favorites: bool) -> String {
        let [favorite_keys, recent_keys] = &self.place_keys;
        let (name, keys) = if favorites {
            (crate::i18n::t("★ 즐겨찾기", "★ Favorites"), favorite_keys)
        } else {
            (crate::i18n::t("최근 방문", "Recent"), recent_keys)
        };
        crate::leader::with_keys(name, keys.clone())
    }

    /// Expanded folders with no listing yet; each is marked as loading.
    pub fn wanted(&mut self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self
            .expanded
            .iter()
            .filter(|p| !self.children.contains_key(*p))
            .cloned()
            .collect();
        out.sort();
        for p in &out {
            self.children.insert(p.clone(), Children::Loading);
        }
        if !out.is_empty() {
            self.changed();
        }
        out
    }

    /// The rows must be built again.
    fn changed(&self) {
        self.cache.borrow_mut().take();
        self.rev.set(self.rev.get() + 1);
    }

    /// Test seam: how many times [`TreeView::rows`] built the rows.
    pub fn row_builds(&self) -> usize {
        self.builds.get()
    }

    /// A listing of `dir` arrived, already in [`sort_subs`] order.
    pub fn loaded(&mut self, dir: &Path, result: Result<Vec<Sub>, String>) {
        self.store(dir, result);
        self.changed();
    }

    /// Keep a listing (the rows are not told; see [`TreeView::changed`]).
    fn store(&mut self, dir: &Path, result: Result<Vec<Sub>, String>) {
        let c = match result {
            Ok(mut subs) => {
                // a hidden folder on the way to the start (or to a place that
                // was shown) is always shown
                for end in std::iter::once(&self.start).chain(&self.ways) {
                    let Some(next) = ancestors_exact(end, self.is_on_server())
                        .into_iter()
                        .find(|a| self.parent_of(a).is_some_and(|p| p == dir))
                        .filter(|n| !subs.iter().any(|s| s.path == *n))
                    else {
                        continue;
                    };
                    let s = Sub {
                        name: next
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        path: next.clone(),
                        link: false,
                    };
                    let at = subs.partition_point(|x| sort_key(x) < sort_key(&s));
                    subs.insert(at, s);
                }
                Children::Ready(subs)
            }
            Err(e) => Children::Failed(e),
        };
        self.children.insert(dir.to_path_buf(), c);
    }

    /// Every row, top to bottom; built once per change of the tree.
    pub fn rows(&self) -> std::sync::Arc<Vec<Row>> {
        if let Some(r) = self.cache.borrow().as_ref() {
            return std::sync::Arc::clone(r);
        }
        let mut out = self.places.clone();
        let name = crate::platform::shown(&self.root);
        self.push(&mut out, &self.root, name, false, 0, Vec::new());
        self.builds.set(self.builds.get() + 1);
        let out = std::sync::Arc::new(out);
        *self.cache.borrow_mut() = Some(std::sync::Arc::clone(&out));
        out
    }

    fn push(
        &self,
        out: &mut Vec<Row>,
        path: &Path,
        name: String,
        link: bool,
        depth: usize,
        lasts: Vec<bool>,
    ) {
        // a link never opens, except on the way to the folder the tree
        // started on, or to a place that was shown (finite: such a path is a
        // chain, not a loop)
        // That one is a folder like any other: open or closed, no link mark.
        let link = link
            && !std::iter::once(&self.start)
                .chain(&self.ways)
                .any(|end| crate::platform::within(end, path));
        let expanded = !link && self.expanded.contains(path);
        let empty =
            expanded && matches!(self.children.get(path), Some(Children::Ready(s)) if s.is_empty());
        out.push(Row {
            path: path.to_path_buf(),
            name,
            depth,
            kind: RowKind::Folder {
                expanded,
                link,
                empty,
            },
            labeled: false,
            lasts: lasts.clone(),
        });
        if !expanded {
            return;
        }
        let placeholder = |kind: RowKind| Row {
            path: path.to_path_buf(),
            name: String::new(),
            depth: depth + 1,
            kind,
            labeled: false,
            lasts: [lasts.as_slice(), &[true]].concat(),
        };
        match self.children.get(path) {
            None | Some(Children::Loading) => out.push(placeholder(RowKind::Loading)),
            Some(Children::Failed(e)) => out.push(placeholder(RowKind::Error(e.clone()))),
            Some(Children::Ready(subs)) => {
                for (i, s) in subs.iter().enumerate() {
                    let last = i + 1 == subs.len();
                    let l = [lasts.as_slice(), &[last]].concat();
                    self.push(out, &s.path, s.name.clone(), s.link, depth + 1, l);
                }
            }
        }
    }

    /// Index of the cursor row (the nearest folder row when the cursor's
    /// folder is not shown).
    pub fn cursor_index(&self, rows: &[Row]) -> usize {
        if let Some(i) = self.on_place {
            return i;
        }
        folder_index(rows, &self.cursor, self.is_on_server()).unwrap_or(self.places.len())
    }

    /// The folder under the cursor (a place's folder when on one).
    pub fn cursor(&self) -> &Path {
        match self.on_place {
            Some(i) => &self.places[i].path,
            None => &self.cursor,
        }
    }

    /// The folder of the highlighted row: the cursor, or while it is not
    /// shown yet (loading, unreadable), the ancestor it shows on. What Enter
    /// opens.
    pub fn shown(&self) -> PathBuf {
        let rows = self.rows();
        rows.get(self.cursor_index(&rows))
            .map_or_else(|| self.cursor.clone(), |r| r.path.clone())
    }

    /// Move by `delta` folder or place rows (placeholders and headings are
    /// skipped).
    pub fn move_by(&mut self, delta: isize) {
        let rows = self.rows();
        let here = self.cursor_index(&rows);
        let place = |i: usize| i < self.places.len();
        let stops: Vec<usize> = (0..rows.len())
            .filter(|&i| matches!(rows[i].kind, RowKind::Folder { .. } | RowKind::Place))
            // (from box to box goes only from the favorites to the recent
            // folders below them)
            .filter(|&i| !self.boxed || place(i) == place(here))
            .collect();
        let at = stops.iter().position(|&i| i == here).unwrap_or(0) as isize;
        let to = (at + delta).clamp(0, stops.len() as isize - 1) as usize;
        if let Some(&i) = stops.get(to) {
            self.goto_row(&rows, i);
        }
    }

    /// Put the cursor on row `i` (a place or a folder).
    fn goto_row(&mut self, rows: &[Row], i: usize) {
        if i < self.places.len() {
            self.on_place = Some(i);
            self.keep_place(i);
        } else {
            self.leave_place();
            self.cursor = rows[i].path.clone();
        }
    }

    pub fn home(&mut self) {
        self.leave_place();
        self.cursor = self.root.clone();
    }

    pub fn end(&mut self) {
        self.move_by(isize::MAX / 2);
    }

    /// Expand the cursor folder; the listing to read (empty if none).
    pub fn expand(&mut self) -> Vec<PathBuf> {
        if self.on_place.is_some() {
            return Vec::new();
        }
        let rows = self.rows();
        let i = self.cursor_index(&rows);
        let RowKind::Folder { link: false, .. } = rows[i].kind else {
            return Vec::new();
        };
        let p = rows[i].path.clone();
        if let Some(search) = self.search.as_mut() {
            search.opened.remove(&p);
        }
        if let Some(skip) = self.walk_skip.as_mut() {
            skip.remove(&p);
        }
        let fresh = self.expanded.insert(p.clone());
        if fresh {
            if matches!(self.children.get(&p), Some(Children::Failed(_))) {
                self.children.remove(&p);
            }
            self.changed();
        }
        // only this folder: scanning every open folder for a missing
        // listing would cost a pass over the whole tree per key
        if self.children.contains_key(&p) {
            return Vec::new();
        }
        self.children.insert(p.clone(), Children::Loading);
        self.changed();
        vec![p]
    }

    /// Is `dir` open?
    pub fn is_expanded(&self, dir: &Path) -> bool {
        self.expanded.contains(dir)
    }

    /// The folder `*` / `_` act on: the one under the cursor, unless that is
    /// a link or a favorite / recent row.
    pub fn all_target(&self) -> Option<PathBuf> {
        if self.on_place.is_some() {
            return None;
        }
        let rows = self.rows();
        let row = rows.get(self.cursor_index(&rows))?;
        matches!(row.kind, RowKind::Folder { link: false, .. }).then(|| row.path.clone())
    }

    /// Close the cursor folder and forget everything below it; the cursor
    /// stays on it. The folder, or None when there is nothing to act on.
    pub fn collapse_all(&mut self) -> Option<PathBuf> {
        let dir = self.all_target()?;
        self.expanded.retain(|p| !crate::platform::within(p, &dir));
        self.children
            .retain(|p, _| !crate::platform::within(p, &dir));
        if let Some(skip) = self.walk_skip.as_mut() {
            skip.insert(dir.clone());
        }
        self.cursor = dir.clone();
        self.changed();
        Some(dir)
    }

    /// An expand-all walk starts: folders the user closes from now on are
    /// not opened again by it.
    pub fn walk_begin(&mut self) {
        self.walk_skip = Some(HashSet::new());
    }

    /// The walk is over (or cancelled).
    pub fn walk_end(&mut self) {
        self.walk_skip = None;
    }

    /// Open and fill the folders a walk read, except those the user closed
    /// (or any below them). The number applied. Costs the depth of each
    /// path: no scan of the tree, and no rows are built.
    pub fn walk_apply(&mut self, batch: Vec<Listing>) -> usize {
        let mut applied = 0;
        for (dir, result) in batch {
            let closed = self
                .walk_skip
                .as_ref()
                .is_some_and(|skip| dir.ancestors().any(|a| skip.contains(a)));
            if closed {
                continue;
            }
            self.expanded.insert(dir.clone());
            if let Some(search) = self.search.as_mut() {
                // read by the walk now: not the search's to close
                search.opened.remove(&dir);
            }
            self.store(&dir, result);
            applied += 1;
        }
        if applied > 0 {
            self.changed();
        }
        applied
    }

    // ---- search ----

    /// Start a search at the cursor.
    pub fn search_open(&mut self) {
        self.search = Some(Search {
            query: String::new(),
            caret: 0,
            folded: String::new(),
            origin: match self.on_place {
                Some(i) => Origin::Place(i),
                None => Origin::Folder(self.cursor.clone()),
            },
            origin_scroll: self.scroll,
            matches: Vec::new(),
            found: Vec::new(),
            current: None,
            opened: HashSet::new(),
            reread: HashSet::new(),
            cache: HashMap::new(),
            fq: crate::fuzzy::Query::parse(""),
            fcache: HashMap::new(),
            ranks: Vec::new(),
            cur_path: None,
            landed: false,
            matches_rev: None,
            list_scroll: 0,
            list_h: 0,
        });
    }

    /// Test seam: passes over the rows made to find matches.
    pub fn search_scans(&self) -> usize {
        self.counts.scans.get()
    }

    /// Test seam: names compared with the query.
    pub fn search_folds(&self) -> usize {
        self.counts.folds.get()
    }

    pub fn search_active(&self) -> bool {
        self.search.is_some()
    }

    pub fn search_query(&self) -> &str {
        self.search.as_ref().map_or("", |s| s.query.as_str())
    }

    /// The caret, as a char index into the query.
    pub fn search_caret(&self) -> usize {
        self.search.as_ref().map_or(0, |s| s.caret)
    }

    /// Row indexes of the rows `folded` is part of (folders and favorite /
    /// recent rows, by the name they show).
    fn matching_rows(
        rows: &[Row],
        folded: &str,
        cache: &mut HashMap<String, bool>,
        counts: &SearchCounts,
    ) -> Vec<usize> {
        if folded.is_empty() {
            return Vec::new();
        }
        counts.scans.set(counts.scans.get() + 1);
        let mut out = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            if !matches!(r.kind, RowKind::Folder { .. } | RowKind::Place) {
                continue;
            }
            let hit = match cache.get(&r.name) {
                Some(h) => *h,
                None => {
                    counts.folds.set(counts.folds.get() + 1);
                    let h = name_matches(&r.name, folded);
                    cache.insert(r.name.clone(), h);
                    h
                }
            };
            if hit {
                out.push(i);
            }
        }
        out
    }

    /// Row indexes of the rows the fuzzy query matches, best first (ties:
    /// the shorter path, then the row order). A folder row is scored as its
    /// path below the root, its own name having to take part; a favorite or
    /// recent row as the text it shows.
    fn fuzzy_rows(
        rows: &[Row],
        root: &Path,
        query: &crate::fuzzy::Query,
        cache: &mut HashMap<String, Option<u32>>,
        counts: &SearchCounts,
    ) -> Vec<usize> {
        if query.is_empty() {
            return Vec::new();
        }
        counts.scans.set(counts.scans.get() + 1);
        let mut ranked: Vec<(std::cmp::Reverse<u32>, usize, usize)> = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            let (head, tail, key) = match &r.kind {
                RowKind::Place => (String::new(), r.name.clone(), format!("\0{}", r.name)),
                RowKind::Folder { .. } => match rel_parts(root, &r.path) {
                    Some((head, tail)) => {
                        let key = format!("{head}{tail}");
                        (head, tail, key)
                    }
                    None => continue,
                },
                _ => continue,
            };
            let score = match cache.get(&key) {
                Some(s) => *s,
                None => {
                    counts.folds.set(counts.folds.get() + 1);
                    let s = crate::fuzzy::with_thread_scorer(|sc| {
                        sc.score_tail_ranked(query, &head, &tail)
                    });
                    cache.insert(key.clone(), s);
                    s
                }
            };
            if let Some(score) = score {
                ranked.push((std::cmp::Reverse(score), key.chars().count(), i));
            }
        }
        ranked.sort_unstable();
        ranked.into_iter().map(|(_, _, i)| i).collect()
    }

    /// The matches of the search's query in `rows`, in the mode it is in.
    fn compute_matches(
        rows: &[Row],
        root: &Path,
        fuzzy: bool,
        s: &mut Search,
        counts: &SearchCounts,
    ) {
        s.matches = if fuzzy {
            Self::fuzzy_rows(rows, root, &s.fq, &mut s.fcache, counts)
        } else {
            Self::matching_rows(rows, &s.folded, &mut s.cache, counts)
        };
    }

    /// The row index a search began on.
    fn origin_index(&self, rows: &[Row], origin: &Origin) -> usize {
        match origin {
            Origin::Place(i) => *i,
            Origin::Folder(p) => {
                folder_index(rows, p, self.is_on_server()).unwrap_or(self.places.len())
            }
        }
    }

    /// Edit the query (a text edit with its caret); the cursor then goes to
    /// the first match at or after where the search began (wrapping), or
    /// back there when the query is empty, and stays when nothing matches.
    /// Whether the text changed.
    pub fn search_edit(&mut self, edit: impl FnOnce(&mut String, &mut usize)) -> bool {
        let Some(mut s) = self.search.take() else {
            return false;
        };
        let before = s.query.clone();
        edit(&mut s.query, &mut s.caret);
        s.caret = s.caret.min(s.query.chars().count());
        let changed = s.query != before;
        if changed {
            // what matched the old query says nothing about the new one, in
            // either scope (the other one may be switched to later)
            s.cache.clear();
            s.fcache.clear();
            s.matches.clear();
            s.matches_rev = None;
        }
        if changed {
            s.folded = crate::pattern::fold_text(&s.query);
            if self.fuzzy {
                s.fq = crate::fuzzy::Query::parse(&s.query);
            }
        }
        let blank = if self.fuzzy {
            s.fq.is_empty()
        } else {
            s.folded.is_empty()
        };
        if changed && self.scope == Scope::All {
            // the walk answers; the cursor stays until it has a match
            s.found.clear();
            s.ranks.clear();
            s.current = None;
            s.cur_path = None;
            s.landed = false;
            if blank {
                // an empty query is no search: back to where it began
                let rows = self.rows();
                let origin = self.origin_index(&rows, &s.origin);
                if origin < rows.len() {
                    self.goto_row(&rows, origin);
                }
            }
        } else if changed {
            let rows = self.rows();
            Self::compute_matches(&rows, &self.root, self.fuzzy, &mut s, &self.counts);
            s.matches_rev = Some(self.rev.get());
            let origin = self.origin_index(&rows, &s.origin);
            let target = if blank {
                Some(origin)
            } else if self.fuzzy {
                // the best match, wherever the search began
                s.matches.first().copied()
            } else {
                first_from(&s.matches, origin)
            };
            if let Some(i) = target.filter(|i| *i < rows.len()) {
                self.goto_row(&rows, i);
            }
        }
        self.search = Some(s);
        changed
    }

    /// Go to the next (`1`) or previous (`-1`) match, wrapping.
    pub fn search_step(&mut self, delta: isize) {
        if self.scope == Scope::All {
            let Some(s) = self.search.as_mut().filter(|s| !s.found.is_empty()) else {
                return;
            };
            let n = s.found.len() as isize;
            let to = match s.current {
                Some(c) => (c as isize + delta).rem_euclid(n),
                None if delta > 0 => 0,
                None => n - 1,
            } as usize;
            self.land_found(to);
            return;
        }
        self.search_refresh_matches();
        let Some(s) = self.search.as_ref() else {
            return;
        };
        let n = s.matches.len() as isize;
        if n == 0 {
            return;
        }
        let rows = self.rows();
        let here = self.cursor_index(&rows);
        let to = match s.matches.iter().position(|m| *m == here) {
            Some(p) => (p as isize + delta).rem_euclid(n) as usize,
            // ranked, not in row order: off the list, an end of it
            None if self.fuzzy => {
                if delta > 0 {
                    0
                } else {
                    n as usize - 1
                }
            }
            // between matches: the nearest one in that direction
            None if delta > 0 => s.matches.iter().position(|m| *m > here).unwrap_or(0),
            None => s
                .matches
                .iter()
                .rposition(|m| *m < here)
                .unwrap_or(n as usize - 1),
        };
        let i = s.matches[to];
        self.goto_row(&rows, i);
    }

    /// The cursor goes to whole-disk match `to`.
    fn land_found(&mut self, to: usize) {
        let Some(s) = self.search.as_mut().filter(|s| to < s.found.len()) else {
            return;
        };
        s.current = Some(to);
        let path = s.found[to].clone();
        s.cur_path = Some(path.clone());
        // stepping is a landing: results that come later leave it be
        s.landed = true;
        self.land(path);
    }

    /// 1-based position of the cursor among the matches (0 when it is on
    /// none) and how many there are.
    pub fn search_status(&self) -> (usize, usize) {
        let Some(s) = self.search.as_ref() else {
            return (0, 0);
        };
        if self.scope == Scope::All {
            return (s.current.map_or(0, |c| c + 1), s.found.len());
        }
        let rows = self.rows();
        let here = self.cursor_index(&rows);
        let pos = s
            .matches
            .iter()
            .position(|m| *m == here)
            .map_or(0, |p| p + 1);
        (pos, s.matches.len())
    }

    fn search_refresh_matches(&mut self) {
        let rev = self.rev.get();
        // the same rows and query: the list stands
        if self
            .search
            .as_ref()
            .is_none_or(|s| s.matches_rev == Some(rev))
        {
            return;
        }
        let rows = self.rows();
        if let Some(s) = self.search.as_mut() {
            Self::compute_matches(&rows, &self.root, self.fuzzy, s, &self.counts);
            s.matches_rev = Some(rev);
        }
    }

    /// Rows were added or removed: update the matches. The cursor stays on
    /// a row that matches; if it is on none it goes to the first match
    /// after where the search began.
    pub fn search_refresh(&mut self) {
        if self.scope == Scope::All {
            return;
        }
        self.search_refresh_matches();
        let Some(s) = self.search.as_ref() else {
            return;
        };
        let rows = self.rows();
        let here = self.cursor_index(&rows);
        if s.matches.is_empty() || s.matches.contains(&here) {
            return;
        }
        let target = if self.fuzzy {
            s.matches.first().copied()
        } else {
            first_from(&s.matches, self.origin_index(&rows, &s.origin))
        };
        if let Some(i) = target {
            self.goto_row(&rows, i);
        }
    }

    /// End the search; the cursor stays where it is.
    pub fn search_accept(&mut self) {
        self.search = None;
    }

    /// End the search; the cursor and the scroll go back to where they
    /// were when it began.
    pub fn search_cancel(&mut self) {
        let Some(s) = self.search.take() else {
            return;
        };
        match s.origin {
            Origin::Place(i) => self.on_place = Some(i),
            Origin::Folder(p) => {
                self.leave_place();
                self.cursor = p;
            }
        }
        self.scroll = s.origin_scroll;
        if !s.opened.is_empty() {
            for dir in &s.opened {
                self.expanded.remove(dir);
                self.children.remove(dir);
            }
            self.reads.clear();
            self.changed();
        }
    }

    // ---- whole-disk scope ----

    /// The scope of the search (it lasts as long as this view).
    pub fn search_scope(&self) -> Scope {
        self.scope
    }

    /// Switch between the opened folders and every folder on disk. Going
    /// back to the opened folders searches the rows again from where the
    /// search began.
    pub fn search_toggle_scope(&mut self) {
        self.scope = match self.scope {
            Scope::Opened => Scope::All,
            Scope::All => Scope::Opened,
        };
        let Some(s) = self.search.as_mut() else {
            return;
        };
        s.found.clear();
        s.ranks.clear();
        s.current = None;
        s.cur_path = None;
        s.landed = false;
        if self.scope == Scope::Opened {
            self.rematch_opened();
        }
    }

    /// Search the rows again for the query, as when the scope or the mode
    /// changed: the cursor goes to the best match, or the first one from
    /// where the search began.
    fn rematch_opened(&mut self) {
        let rows = self.rows();
        let rev = self.rev.get();
        let Some(s) = self.search.as_mut() else {
            return;
        };
        Self::compute_matches(&rows, &self.root, self.fuzzy, s, &self.counts);
        s.matches_rev = Some(rev);
        let matches = s.matches.clone();
        let origin = s.origin.clone();
        let origin = self.origin_index(&rows, &origin);
        let target = if self.fuzzy {
            matches.first().copied()
        } else {
            first_from(&matches, origin)
        };
        if let Some(i) = target {
            self.goto_row(&rows, i);
        }
    }

    /// Fuzzy matching on or off (it lasts as long as this view). The query
    /// is searched again the other way, from where the search began.
    pub fn search_toggle_fuzzy(&mut self) {
        self.fuzzy = !self.fuzzy;
        let Some(s) = self.search.as_mut() else {
            return;
        };
        s.fq = if self.fuzzy {
            crate::fuzzy::Query::parse(&s.query)
        } else {
            crate::fuzzy::Query::parse("")
        };
        s.cache.clear();
        s.fcache.clear();
        s.matches.clear();
        s.matches_rev = None;
        // a whole-disk search starts over: its walk is the app's to restart
        s.found.clear();
        s.ranks.clear();
        s.current = None;
        s.cur_path = None;
        s.landed = false;
        let blank = if self.fuzzy {
            s.fq.is_empty()
        } else {
            s.folded.is_empty()
        };
        if blank {
            // no search for this query: back to where it began, as editing
            // the query to nothing goes
            let origin = s.origin.clone();
            let rows = self.rows();
            let origin = self.origin_index(&rows, &origin);
            if origin < rows.len() {
                self.goto_row(&rows, origin);
            }
        } else if self.scope == Scope::Opened {
            self.rematch_opened();
        }
    }

    /// Is fuzzy matching on?
    pub fn search_fuzzy(&self) -> bool {
        self.fuzzy
    }

    /// Does the query look for something? (Not when it is empty, or in
    /// fuzzy mode has no word that has to match.)
    pub fn search_effective(&self) -> bool {
        self.search.as_ref().is_some_and(|s| {
            if self.fuzzy {
                !s.fq.is_empty()
            } else {
                !s.folded.is_empty()
            }
        })
    }

    /// The fuzzy query a whole-disk search walks for, if it has one.
    pub fn search_fuzzy_query(&self) -> Option<crate::fuzzy::Query> {
        self.search
            .as_ref()
            .filter(|_| self.fuzzy)
            .map(|s| s.fq.clone())
            .filter(|q| !q.is_empty())
    }

    /// The query as compared (for a whole-disk search), None when empty.
    pub fn search_folded(&self) -> Option<&str> {
        self.search
            .as_ref()
            .map(|s| s.folded.as_str())
            .filter(|f| !f.is_empty())
    }

    /// Matches a whole-disk search found, in the order found. The first one
    /// takes the cursor if there is no current match; later ones never do.
    pub fn search_found_push(&mut self, hits: Vec<PathBuf>) {
        if self.scope != Scope::All {
            return;
        }
        let Some(s) = self.search.as_mut() else {
            return;
        };
        s.found.extend(hits);
        if s.current.is_none() && !s.found.is_empty() {
            s.current = Some(0);
            let path = s.found[0].clone();
            self.land(path);
        }
    }

    /// Hits a fuzzy whole-disk search found (score and path), in the order
    /// found. They join the best ones kept so far: the list stays best
    /// first (higher score, then the shorter path, then path order) and at
    /// most [`FIND_CAP`] long. The cursor does not move for them until
    /// [`TreeView::search_fuzzy_land`] (or a step) puts it on a hit; after
    /// that it stays on its hit, whatever order the list takes (or leaves
    /// the list).
    pub fn search_found_push_scored(&mut self, hits: Vec<(u32, PathBuf)>) {
        self.search_found_push_capped(hits, FIND_CAP);
    }

    /// [`TreeView::search_found_push_scored`] keeping at most `cap` (what
    /// the walk keeps).
    pub fn search_found_push_capped(&mut self, hits: Vec<(u32, PathBuf)>, cap: usize) {
        if self.scope != Scope::All || !self.fuzzy || hits.is_empty() {
            return;
        }
        let Some(s) = self.search.as_mut() else {
            return;
        };
        let mut all: Vec<Rank> = std::mem::take(&mut s.found)
            .into_iter()
            .zip(std::mem::take(&mut s.ranks))
            .map(|(path, (score, len))| Rank { score, len, path })
            .collect();
        all.extend(hits.into_iter().map(|(score, path)| Rank {
            score,
            len: rank_len(&self.root, &path),
            path,
        }));
        all.sort_unstable();
        all.truncate(cap);
        s.ranks = all.iter().map(|r| (r.score, r.len)).collect();
        s.found = all.into_iter().map(|r| r.path).collect();
        // the hit the cursor is on, wherever it is now (or none)
        s.current = s
            .cur_path
            .as_ref()
            .and_then(|c| s.found.iter().position(|p| p == c));
    }

    /// Has the cursor landed on a fuzzy whole-disk search's results yet?
    pub fn search_landed(&self) -> bool {
        self.search.as_ref().is_some_and(|s| s.landed)
    }

    /// Land the cursor on the best hit so far, once (see
    /// [`TreeView::search_found_push_capped`]).
    pub fn search_fuzzy_land(&mut self) {
        if self.scope != Scope::All || !self.fuzzy {
            return;
        }
        let Some(s) = self.search.as_mut().filter(|s| !s.landed) else {
            return;
        };
        let Some(first) = s.found.first().cloned() else {
            return;
        };
        s.landed = true;
        s.current = Some(0);
        s.cur_path = Some(first.clone());
        self.land(first);
    }

    /// Put the cursor on `path`, opening the folders above it so that it
    /// shows once they are read (what has to be read is in `take_reads`).
    fn land(&mut self, path: PathBuf) {
        let mut rows_changed = false;
        let mut opened = Vec::new();
        for dir in ancestors_exact(&path, self.is_on_server()).iter().skip(1) {
            if self.expanded.insert(dir.to_path_buf()) {
                opened.push(dir.to_path_buf());
                rows_changed = true;
            }
            if !self.children.contains_key(dir) {
                self.children.insert(dir.to_path_buf(), Children::Loading);
                self.reads.push(dir.to_path_buf());
                rows_changed = true;
            }
        }
        // a listing read before the match, or a folder on the way to it,
        // existed: read it again, once (what it held stays until then: the
        // tree below must not go away meanwhile)
        for step in chain(&path, self.is_on_server()) {
            if let Some(parent) = self.parent_of(&step)
                && let Some(Children::Ready(subs)) = self.children.get(&parent)
                && !subs.iter().any(|s| s.path == step)
                && self
                    .search
                    .as_mut()
                    .is_some_and(|s| s.reread.insert(parent.clone()))
            {
                self.reads.push(parent);
            }
        }
        if let Some(s) = self.search.as_mut() {
            s.opened.extend(opened);
        }
        self.leave_place();
        self.cursor = path;
        // moving the cursor alone changes no row
        if rows_changed {
            self.changed();
        }
    }

    /// Reads the tree must start (the folders a match needed opened).
    pub fn take_reads(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.reads)
    }

    /// Collapse the cursor folder, or when it is collapsed (or a link) go
    /// to its parent.
    pub fn collapse(&mut self) {
        if self.on_place.is_some() {
            return;
        }
        let rows = self.rows();
        let i = self.cursor_index(&rows);
        let p = rows[i].path.clone();
        match rows[i].kind {
            RowKind::Folder {
                expanded: true,
                link: false,
                ..
            } if p != self.root || self.expanded.contains(&p) => {
                // the cursor may sit below, on a row not shown yet: it
                // lands on the folder it showed on
                self.cursor = p.clone();
                if let Some(skip) = self.walk_skip.as_mut() {
                    skip.insert(p.clone());
                }
                self.expanded.remove(&p);
                // a later expand reads it afresh
                self.children.remove(&p);
                self.changed();
            }
            _ => {
                if let Some(parent) = self.parent_of(&p).filter(|_| p != self.root) {
                    self.cursor = parent;
                }
            }
        }
    }
}

/// Inside width from which the tree shares its area with the matches.
pub const SPLIT_MIN: usize = 60;

/// Columns of the tree and of the matches (with their divider) when the
/// area is `inner` wide; None when it is too narrow for both.
pub fn split_widths(inner: usize) -> Option<(usize, usize)> {
    (inner >= SPLIT_MIN).then(|| (inner - inner / 2, inner / 2))
}

/// The part of the list of matches that shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HitWindow {
    pub total: usize,
    /// Index of the current match in the whole list.
    pub current: Option<usize>,
    /// Index of the first row shown.
    pub top: usize,
    /// The folders of the rows shown (empty for a row that is gone).
    pub paths: Vec<PathBuf>,
}

fn is_sep(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// One row of the list: the name, and the folder it is in (to be drawn
/// dimmed, after two blanks). Together at most `width` columns. The name
/// comes first and is only cut when it alone is too long; the folder loses
/// its left end (`…/foo/bar`), whole folders where it can. `home` is
/// written `~`.
pub fn hit_line(path: &Path, home: Option<&Path>, width: usize) -> (String, String) {
    use unicode_width::UnicodeWidthStr;
    let shown = crate::platform::shown_path(path);
    let raw = match shown.file_name() {
        Some(n) => n.to_string_lossy().into_owned(),
        None => shown.to_string_lossy().into_owned(),
    };
    let name = crate::compare_view::sanitize_upto(&raw, width);
    let name_w = name.width();
    if name_w > width {
        return (
            crate::ui::fit_width(&name, width).trim_end().to_string(),
            String::new(),
        );
    }
    let Some(parent) = shown.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return (name, String::new());
    };
    // the blanks between, and at least `…` and a letter of the folder
    let Some(room) = (width - name_w).checked_sub(2).filter(|r| *r >= 2) else {
        return (name, String::new());
    };
    let dir = crate::compare_view::sanitize(&crate::ui::tilde_with(parent, home));
    if dir.width() <= room {
        return (name, dir);
    }
    let cut = crate::ui::tail_width(&dir, room);
    // not in the middle of a name, when a whole one is left to show
    let dir = match cut.strip_prefix('…') {
        Some(rest) if !rest.starts_with(is_sep) => match rest.find(is_sep) {
            Some(i) => format!("…{}", &rest[i..]),
            None => cut,
        },
        _ => cut,
    };
    (name, dir)
}

/// The title over the list: where the current match is, and how many.
pub fn hits_title(current: Option<usize>, total: usize) -> String {
    match current {
        Some(c) => {
            let at = c + 1;
            crate::tr!("찾은 폴더 {at}/{total}", "Found folders {at}/{total}")
        }
        None => crate::tr!("찾은 폴더 {total}", "Found folders {total}"),
    }
}

impl TreeView {
    /// Is the list of matches shown beside the tree? (A search with a query.)
    pub fn search_split(&self) -> bool {
        self.search.as_ref().is_some_and(|s| !s.query.is_empty())
    }

    /// The rows of the list that show in `h` lines: the matches in the
    /// order the arrow keys go through them, scrolled to keep the current
    /// one in view. Only those rows are made.
    pub fn hit_window(&mut self, h: usize) -> HitWindow {
        if self.scope == Scope::Opened {
            self.search_refresh_matches();
        }
        let rows = self.rows();
        let here = (self.scope == Scope::Opened).then(|| self.cursor_index(&rows));
        let Some(s) = self.search.as_mut() else {
            return HitWindow::default();
        };
        s.list_h = h;
        let (total, current) = match here {
            None => (s.found.len(), s.current),
            Some(here) => (s.matches.len(), s.matches.iter().position(|m| *m == here)),
        };
        let top = match current {
            Some(c) => crate::ui::visible_offset(c, s.list_scroll, h),
            None => s.list_scroll,
        }
        .min(total.saturating_sub(h));
        s.list_scroll = top;
        let end = (top + h).min(total);
        let paths: Vec<PathBuf> = (top..end)
            .map(|i| match here {
                None => s.found[i].clone(),
                Some(_) => rows
                    .get(s.matches[i])
                    .map(|r| r.path.clone())
                    .unwrap_or_default(),
            })
            .collect();
        self.counts.hits.set(self.counts.hits.get() + paths.len());
        HitWindow {
            total,
            current,
            top,
            paths,
        }
    }

    /// Test seam: rows built for the list.
    pub fn search_hit_rows(&self) -> usize {
        self.counts.hits.get()
    }

    /// Go a page (the height the list was drawn with) on in the matches
    /// (`1`) or back (`-1`). It stops at the ends, and the cursor lands once,
    /// on the folder it arrives at.
    pub fn search_page(&mut self, pages: isize) {
        let page = match self.search.as_ref().map_or(0, |s| s.list_h) {
            0 => 10,
            h => h as isize,
        };
        let by = pages.saturating_mul(page);
        if self.scope == Scope::All {
            let Some(s) = self.search.as_ref().filter(|s| !s.found.is_empty()) else {
                return;
            };
            let last = s.found.len() as isize - 1;
            let to = match s.current {
                Some(c) => (c as isize).saturating_add(by).clamp(0, last),
                None if by > 0 => 0,
                None => last,
            };
            self.land_found(to as usize);
            return;
        }
        self.search_refresh_matches();
        let Some(s) = self.search.as_ref().filter(|s| !s.matches.is_empty()) else {
            return;
        };
        let rows = self.rows();
        let here = self.cursor_index(&rows);
        let last = s.matches.len() as isize - 1;
        let to = match s.matches.iter().position(|m| *m == here) {
            Some(p) => (p as isize).saturating_add(by).clamp(0, last),
            None if by > 0 => 0,
            None => last,
        };
        let i = s.matches[to as usize];
        self.goto_row(&rows, i);
    }

    /// The cursor goes to the folder above, whatever is open (nothing
    /// closes). On the root, or a favorites or recent row, it stays.
    pub fn go_parent(&mut self) {
        if self.on_place.is_some() {
            return;
        }
        let rows = self.rows();
        let Some(row) = rows
            .get(self.cursor_index(&rows))
            .filter(|r| matches!(r.kind, RowKind::Folder { .. }) && r.path != self.root)
        else {
            return;
        };
        if let Some(parent) = self.parent_of(&row.path) {
            self.cursor = parent;
        }
    }
}

/// The first of the sorted `matches` at or after `from`, else the first.
fn first_from(matches: &[usize], from: usize) -> Option<usize> {
    matches
        .iter()
        .find(|m| **m >= from)
        .or_else(|| matches.first())
        .copied()
}

fn sort_key(s: &Sub) -> (String, String) {
    (s.name.to_lowercase(), s.name.clone())
}

/// Case-insensitive name order (on the worker: a big folder is not sorted
/// on the UI thread).
pub fn sort_subs(subs: &mut [Sub]) {
    subs.sort_by_cached_key(sort_key);
}

/// The subfolders of `dir` (and links to folders) in [`sort_subs`] order,
/// hidden ones only with `hidden`. Blocking: call off the UI thread.
pub fn read_subdirs(dir: &Path, hidden: bool) -> Result<Vec<Sub>, String> {
    let rd = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let Ok(ft) = e.file_type() else { continue };
        let path = crate::platform::join_exact(dir, &e.file_name());
        let link = ft.is_symlink();
        let is_dir = if link {
            std::fs::metadata(&path).is_ok_and(|m| m.is_dir())
        } else {
            ft.is_dir()
        };
        if !is_dir {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if !hidden
            && e.metadata().map_or(name.starts_with('.'), |m| {
                crate::panel::is_hidden(&name, &m)
            })
        {
            continue;
        }
        out.push(Sub { name, path, link });
    }
    sort_subs(&mut out);
    Ok(out)
}

/// [`read_subdirs`] on a server, as the panel reads it.
pub fn read_server_subdirs(
    session: &crate::session::RemoteSession,
    dir: &Path,
    hidden: bool,
) -> Result<Vec<Sub>, String> {
    use crate::panel::EntryKind;
    let (entries, _) = session.list(dir, hidden)?;
    let mut out: Vec<Sub> = entries
        .into_iter()
        .filter_map(|e| {
            let link = match e.kind {
                EntryKind::Dir => false,
                EntryKind::Symlink {
                    target_is_dir: true,
                } => true,
                _ => return None,
            };
            let path = match session.is_sftp() {
                true => crate::sftp_panel::join(dir, &e.os_name),
                false => dir.join(&e.os_name),
            };
            Some(Sub {
                name: e.name,
                path,
                link,
            })
        })
        .collect();
    sort_subs(&mut out);
    Ok(out)
}

/// Most folders an expand-all reads.
pub const WALK_CAP: usize = 10_000;

/// Most folders an expand-all reads on a server, where each is a question
/// over the network.
pub const WALK_CAP_SERVER: usize = 500;

/// Most subfolders an expand-all lets itself list in all.
pub const WALK_LISTED_CAP: usize = 100_000;

/// Listings sent together by a walk (and what a level may leave unsent).
pub const WALK_BATCH: usize = 16;

/// Reads one tree folder (blocking), as the app's `tree_reader`.
pub type DirReader<'a> = &'a dyn Fn(&Path, bool) -> Result<Vec<Sub>, String>;

/// What a walk needs from the world; tests replace the lookups.
pub struct WalkEnv<'a> {
    pub hidden: bool,
    pub reader: DirReader<'a>,
    /// The device a folder is on (None where unknown: nothing is skipped).
    pub device: &'a dyn Fn(&Path) -> Option<u64>,
    pub cancel: &'a std::sync::atomic::AtomicBool,
    pub cap: usize,
    /// The folder the tree started on: its device and its ancestors' are
    /// the ones a walk may enter (on macOS `/` and `/Users` differ).
    pub home: &'a Path,
    /// A folder that is another way to a folder already covered (macOS's
    /// `/System/Volumes/Data`): not entered from above. See [`volume_alias`].
    pub alias: &'a dyn Fn(&Path) -> bool,
    /// Most subfolders a walk lets itself list in all (memory is bounded by
    /// what was listed, not only by the folders read).
    pub max_listed: usize,
}

/// `/System/Volumes/Data`, the volume macOS also shows as `/`'s `/Users`,
/// `/Library`...: the same folders (same inodes, same device) under a second
/// path.
pub fn is_data_volume_alias(path: &Path) -> bool {
    path == Path::new("/System/Volumes/Data")
}

/// [`is_data_volume_alias`] where it applies (macOS only).
pub fn volume_alias(path: &Path) -> bool {
    cfg!(target_os = "macos") && is_data_volume_alias(path)
}

/// A folder of a server that is no disk (`/proc`), or [`volume_alias`] there.
pub fn no_disk_on_server(path: &Path) -> bool {
    let kernel = ["/proc", "/sys", "/dev"];
    kernel.iter().any(|k| path == Path::new(k)) || is_data_volume_alias(path)
}

/// No folder is an alias of another.
pub fn no_alias(_: &Path) -> bool {
    false
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WalkSummary {
    /// Folders read (and sent).
    pub folders: usize,
    /// Stopped at the cap with folders left unread.
    pub capped: bool,
    /// The stop was the limit on listed subfolders, not the folder cap.
    pub listed_limit: bool,
    pub cancelled: bool,
}

/// Read `root` and everything below it, level by level, sending the
/// listings in batches to `send` (which says false when nobody listens any
/// more). Links and folders on another device than `root` are listed but
/// not entered; an unreadable folder is sent as its error and the walk goes
/// on. Blocking: run it on a worker.
pub fn walk(root: &Path, env: &WalkEnv, send: &mut dyn FnMut(Vec<Listing>) -> bool) -> WalkSummary {
    use std::sync::atomic::Ordering::Relaxed;
    let mut sum = WalkSummary::default();
    let allowed = allowed_devices(root, env.home, env.device);
    let mut level = vec![root.to_path_buf()];
    let mut batch: Vec<Listing> = Vec::new();
    // Send what is gathered; false when the walk must end.
    let flush = |batch: &mut Vec<Listing>,
                 send: &mut dyn FnMut(Vec<Listing>) -> bool,
                 sum: &mut WalkSummary| {
        if batch.is_empty() {
            return true;
        }
        if env.cancel.load(Relaxed) || !send(std::mem::take(batch)) {
            sum.cancelled = true;
            return false;
        }
        true
    };
    let mut listed = 0usize;
    while !level.is_empty() {
        let mut next = Vec::new();
        for dir in level {
            if sum.folders >= env.cap || listed >= env.max_listed {
                sum.capped = true;
                sum.listed_limit = sum.folders < env.cap;
                flush(&mut batch, send, &mut sum);
                return sum;
            }
            if env.cancel.load(Relaxed) {
                sum.cancelled = true;
                return sum;
            }
            let result = (env.reader)(&dir, env.hidden);
            if env.cancel.load(Relaxed) {
                sum.cancelled = true;
                return sum;
            }
            // what may be entered, before the listing is handed over
            let candidates: Vec<PathBuf> = match &result {
                Ok(subs) => {
                    listed += subs.len();
                    subs.iter()
                        .filter(|s| !s.link)
                        .filter(|s| !(env.alias)(&s.path) || crate::platform::within(root, &s.path))
                        .map(|s| s.path.clone())
                        .collect()
                }
                Err(_) => Vec::new(),
            };
            sum.folders += 1;
            batch.push((dir, result));
            // The listing goes out before the children are statted: a
            // child on a dead mount must not hold back what is finished.
            let stats = !allowed.is_empty() && !candidates.is_empty();
            if (batch.len() >= WALK_BATCH || stats) && !flush(&mut batch, send, &mut sum) {
                return sum;
            }
            for path in candidates {
                if env.cancel.load(Relaxed) {
                    sum.cancelled = true;
                    return sum;
                }
                if may_enter(&allowed, env.device, &path) {
                    next.push(path);
                }
            }
        }
        // a level's listings go out before the next one is read
        if !flush(&mut batch, send, &mut sum) {
            return sum;
        }
        level = next;
    }
    sum
}

/// Which folders the search looks in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Scope {
    /// The folders already read and shown.
    #[default]
    Opened,
    /// Every folder on disk (found by a walk), opened or not.
    All,
}

/// Most matches a whole-disk search keeps.
pub const FIND_CAP: usize = 1_000;

/// The totals of a running search, read by the UI at its own pace (no
/// message per step: a slow UI never slows the walk).
#[derive(Debug, Default)]
pub struct FindCounts {
    /// Folders read.
    pub scanned: std::sync::atomic::AtomicUsize,
    /// Folders and entries that could not be read.
    pub errors: std::sync::atomic::AtomicUsize,
    /// A fuzzy search: every match so far, kept or not.
    pub matched: std::sync::atomic::AtomicUsize,
}

/// What a whole-disk search needs from the world.
pub struct FindEnv {
    pub hidden: bool,
    pub device: crate::pwalk::DeviceFn,
    pub cancel: Arc<std::sync::atomic::AtomicBool>,
    /// The query as compared ([`crate::pattern::fold_text`]); never empty.
    pub folded: String,
    /// The folder the tree started on: searched first, then its ancestors.
    pub home: PathBuf,
    pub cap: usize,
    /// See [`WalkEnv::alias`].
    pub alias: crate::pwalk::AliasFn,
    /// See [`crate::pwalk::Rules::away`].
    pub away: Option<crate::cloud::AwayEntry>,
    /// Threads to walk with (at most [`crate::pwalk::MAX_THREADS`]).
    pub threads: usize,
    pub counts: Arc<FindCounts>,
}

/// Matches found since the last batch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FindBatch {
    pub hits: Vec<PathBuf>,
    /// A fuzzy search: the score of each hit.
    pub scores: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindSummary {
    pub scanned: usize,
    pub errors: usize,
    pub found: usize,
    pub capped: bool,
    pub cancelled: bool,
}

/// Do the names of folders match the query? The one comparison both
/// searches use: composed (NFC) and lowercase, a part of the name.
pub fn name_matches(name: &str, folded: &str) -> bool {
    !folded.is_empty() && crate::pattern::fold_text(name).contains(folded)
}

/// A folder as a fuzzy candidate: its path below `root`, `/` between the
/// names, split into what is above its own name (with the last `/`) and the
/// name. None for `root` itself and for what is not below it.
fn rel_parts(root: &Path, path: &Path) -> Option<(String, String)> {
    use std::path::Component;
    let rel = path.strip_prefix(root).ok()?;
    let mut names: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let tail = names.pop()?;
    let mut head = String::new();
    for n in names {
        head.push_str(&n);
        head.push('/');
    }
    Some((head, tail))
}

/// How long the candidate [`rel_parts`] makes is, in characters.
fn rank_len(root: &Path, path: &Path) -> usize {
    rel_parts(root, path).map_or(0, |(h, t)| h.chars().count() + t.chars().count())
}

/// A fuzzy hit, ordered best first: the higher score, then the shorter
/// path, then the path order. A total order, so what is kept and how it is
/// listed never depends on which thread was first.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rank {
    score: u32,
    len: usize,
    path: PathBuf,
}

impl Ord for Rank {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .score
            .cmp(&self.score)
            .then(self.len.cmp(&other.len))
            .then_with(|| self.path.cmp(&other.path))
    }
}

impl PartialOrd for Rank {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// The note under the search line for a fuzzy query with no word that has
/// to match (only `!` words so far).
pub fn fuzzy_blank_note() -> String {
    crate::i18n::t(
        "찾을 단어가 아직 없음 (`!` 단어는 제외만 하니 맞출 단어를 더하세요)",
        "Nothing to search for yet: `!` words only leave out; add a word to match",
    )
    .to_string()
}

/// The note when a fuzzy search matched more than it keeps.
pub fn fuzzy_cap_note(shown: usize, matched: usize) -> String {
    crate::tr!(
        "일치 {matched}개 중 점수 상위 {shown}개만 보여 줌 (한도)",
        "Showing the best {shown} of {matched} matches (limit)"
    )
}

type FindSend = Arc<dyn Fn(FindBatch) -> bool + Send + Sync>;

/// What the threads of a search share. The lock around the hits also keeps
/// the batches in order.
struct FindShared {
    folded: String,
    cap: usize,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    counts: Arc<FindCounts>,
    send: FindSend,
    hits: std::sync::Mutex<Vec<PathBuf>>,
    pending: std::sync::atomic::AtomicUsize,
    found: std::sync::atomic::AtomicUsize,
    /// A batch could not go out: nobody listens (or it was cancelled).
    stopped: std::sync::atomic::AtomicBool,
}

impl FindShared {
    /// Send the hits gathered; false ends the search.
    fn flush(&self, mut hits: std::sync::MutexGuard<'_, Vec<PathBuf>>) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if hits.is_empty() {
            return true;
        }
        let batch = FindBatch {
            hits: std::mem::take(&mut *hits),
            scores: Vec::new(),
        };
        self.pending.store(0, Relaxed);
        self.deliver(batch)
    }

    fn deliver(&self, batch: FindBatch) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        if self.cancel.load(Relaxed) || !(self.send)(batch) {
            self.stopped.store(true, Relaxed);
            return false;
        }
        true
    }

    fn flush_now(&self) -> bool {
        self.flush(self.hits.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// A match: kept (in the order found), and the search ends at the cap.
    fn hit(&self, path: &Path) -> crate::pwalk::Flow {
        use crate::pwalk::Flow;
        use std::sync::atomic::Ordering::Relaxed;
        let mut hits = self.hits.lock().unwrap_or_else(|e| e.into_inner());
        if self.found.load(Relaxed) >= self.cap {
            return Flow::Quit;
        }
        // as the tree and the panels spell it: plain unless the name needs more
        hits.push(crate::platform::exact(path));
        self.pending.store(hits.len(), Relaxed);
        let found = self.found.fetch_add(1, Relaxed) + 1;
        if found >= self.cap {
            self.flush(hits);
            return Flow::Quit;
        }
        Flow::Continue
    }
}

/// The best hits kept (at most the cap: the worst on top of the heap), and
/// those not sent yet (always among the kept ones).
#[derive(Default)]
struct Top {
    best: std::collections::BinaryHeap<Rank>,
    kept: HashSet<PathBuf>,
    pending: HashMap<PathBuf, u32>,
}

/// How long a fuzzy search gathers hits before it hands them over
/// ([`FuzzySpec::gather`]), and how many it holds at most before it does so
/// at once.
pub const GATHER_PERIOD: std::time::Duration = std::time::Duration::from_millis(50);
const GATHER_HITS: usize = 256;

/// What the last try to hand over hits came to.
enum Handed {
    Nothing,
    Sent,
    Full,
    Closed,
}

/// What the threads of a fuzzy search share, on top of [`FindShared`] (its
/// `found` counts every match, and its `hits` stay unused).
struct FuzzyShared {
    base: Arc<FindShared>,
    query: crate::fuzzy::Query,
    /// What a candidate's path is below.
    root: PathBuf,
    send: FuzzySend,
    top: std::sync::Mutex<Top>,
    /// The top is full, and the score of its worst: a hit below it is out
    /// without the lock.
    full: std::sync::atomic::AtomicBool,
    floor: std::sync::atomic::AtomicU32,
    /// The receiver had no room at the last try: the count trigger waits
    /// for the gatherer's next try instead of taking the hits out and
    /// putting them back for each new one.
    blocked: std::sync::atomic::AtomicBool,
}

impl FuzzyShared {
    fn new(
        base: Arc<FindShared>,
        query: crate::fuzzy::Query,
        root: PathBuf,
        send: FuzzySend,
    ) -> FuzzyShared {
        FuzzyShared {
            base,
            query,
            root,
            send,
            top: Default::default(),
            full: Default::default(),
            floor: Default::default(),
            blocked: Default::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Top> {
        self.top.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Hand over what is gathered. Never blocks, and never holds the lock
    /// while it hands over: a receiver that has no room gives the batch
    /// back, and what has been pushed out of the best in the meantime is
    /// left out.
    fn try_flush(&self) -> Handed {
        use std::sync::atomic::Ordering::Relaxed;
        if self.base.cancel.load(Relaxed) {
            self.base.stopped.store(true, Relaxed);
            return Handed::Closed;
        }
        let (scores, hits): (Vec<u32>, Vec<PathBuf>) = {
            let mut top = self.lock();
            if top.pending.is_empty() {
                return Handed::Nothing;
            }
            std::mem::take(&mut top.pending)
                .into_iter()
                .map(|(p, s)| (s, p))
                .unzip()
        };
        match (self.send)(FindBatch { hits, scores }) {
            Delivery::Sent => Handed::Sent,
            Delivery::Full(back) => {
                let mut top = self.lock();
                for (path, score) in back.hits.into_iter().zip(back.scores) {
                    if top.kept.contains(&path) {
                        top.pending.insert(path, score);
                    }
                }
                self.blocked.store(true, Relaxed);
                Handed::Full
            }
            Delivery::Closed => {
                self.base.stopped.store(true, Relaxed);
                Handed::Closed
            }
        }
    }

    /// The end of the search: what is left goes over, waiting for the
    /// receiver if it has to (this is a worker; a cancel ends the wait).
    fn flush_final(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        loop {
            match self.try_flush() {
                Handed::Nothing | Handed::Closed => return,
                Handed::Sent => {}
                Handed::Full => {
                    if self.base.cancel.load(Relaxed) {
                        self.base.stopped.store(true, Relaxed);
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
        }
    }

    /// Score a folder on this thread; what matches is counted, and kept if
    /// it is among the best `cap` so far (the walk goes on: a better one
    /// may come).
    fn offer(&self, path: &Path) -> crate::pwalk::Flow {
        use crate::pwalk::Flow;
        use std::sync::atomic::Ordering::Relaxed;
        let Some((head, tail)) = rel_parts(&self.root, path) else {
            return Flow::Continue;
        };
        #[cfg(test)]
        if path.file_name().is_some_and(|n| n == "boom-panic-score") {
            panic!("scoring broke");
        }
        let Some(score) =
            crate::fuzzy::with_thread_scorer(|s| s.score_tail_ranked(&self.query, &head, &tail))
        else {
            return Flow::Continue;
        };
        self.base.found.fetch_add(1, Relaxed);
        self.base.counts.matched.fetch_add(1, Relaxed);
        let cap = self.base.cap;
        if cap == 0 || (self.full.load(Relaxed) && score < self.floor.load(Relaxed)) {
            return Flow::Continue;
        }
        let rank = Rank {
            score,
            len: head.chars().count() + tail.chars().count(),
            path: path.to_path_buf(),
        };
        let gathered = {
            let mut top = self.lock();
            if top.best.len() >= cap {
                // better than the worst kept (the order is total), or out
                if top.best.peek().is_some_and(|worst| rank >= *worst) {
                    return Flow::Continue;
                }
                if let Some(out) = top.best.pop() {
                    top.kept.remove(&out.path);
                    top.pending.remove(&out.path);
                }
            }
            top.kept.insert(rank.path.clone());
            top.pending.insert(rank.path.clone(), score);
            top.best.push(rank);
            if top.best.len() >= cap
                && let Some(worst) = top.best.peek()
            {
                self.floor.store(worst.score, Relaxed);
                self.full.store(true, Relaxed);
            }
            top.pending.len()
        };
        if gathered >= GATHER_HITS && !self.blocked.load(Relaxed) {
            self.try_flush();
        }
        Flow::Continue
    }
}

/// Hands over what a fuzzy search has gathered, every gathering period, whatever
/// the walkers are doing (one stuck in a dead mount holds nothing back).
/// Ends with the search, or when it is dropped.
struct Gatherer {
    done: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Gatherer {
    fn start(shared: Arc<FuzzyShared>, period: std::time::Duration) -> Gatherer {
        use std::sync::atomic::Ordering::Relaxed;
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&done);
        let spawned = std::thread::Builder::new()
            .name("hdir-tree-gather".into())
            .spawn(move || {
                while !flag.load(Relaxed) {
                    std::thread::park_timeout(period);
                    if flag.load(Relaxed) {
                        break;
                    }
                    if matches!(shared.try_flush(), Handed::Closed) {
                        break;
                    }
                    // the queue took it: the count trigger may try again
                    shared.blocked.store(false, Relaxed);
                }
            });
        Gatherer {
            done,
            thread: spawned.ok(),
        }
    }

    /// Stop it and wait for it: what it took is handed over (or given back
    /// to the pending hits) when this returns, so the last flush sees all.
    fn stop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

impl Drop for Gatherer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// One folder tree of the search (the start folder's, or an ancestor's).
struct FindPhase {
    shared: Arc<FindShared>,
    /// The child walked before: done, and matched.
    prev: Option<PathBuf>,
}

impl crate::pwalk::Visit for FindPhase {
    fn folder(&self, f: &crate::pwalk::Folder) -> crate::pwalk::Flow {
        use crate::pwalk::Flow;
        if self.prev.as_deref() == Some(f.path) {
            return Flow::Skip;
        }
        if name_matches(f.name, &self.shared.folded) {
            return self.shared.hit(f.path);
        }
        Flow::Continue
    }

    fn link_named(&self, name: &str) -> bool {
        // a link only ever matters by its name (it is never entered)
        name_matches(name, &self.shared.folded)
    }

    fn before_blocking(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        // what was found goes out before a look at the disk that may block
        self.shared.pending.load(Relaxed) == 0 || self.shared.flush_now()
    }

    fn entered(&self, _path: &Path) {
        self.shared
            .counts
            .scanned
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn failed(&self) {
        self.shared
            .counts
            .errors
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// [`FindPhase`] of a fuzzy search.
struct FuzzyPhase {
    shared: Arc<FuzzyShared>,
    prev: Option<PathBuf>,
}

impl crate::pwalk::Visit for FuzzyPhase {
    fn folder(&self, f: &crate::pwalk::Folder) -> crate::pwalk::Flow {
        use crate::pwalk::Flow;
        if self.prev.as_deref() == Some(f.path) {
            return Flow::Skip;
        }
        // the walk runs on the exact spelling; the search keys by the usual one
        self.shared.offer(&crate::platform::exact(f.path))
    }

    fn link_named(&self, _name: &str) -> bool {
        true
    }

    fn link_path(&self, path: &Path, _name: &str) -> bool {
        // a link is looked at (that may block: a dead mount) only when its
        // path matches, as a folder's would
        let Some((head, tail)) = rel_parts(&self.shared.root, &crate::platform::exact(path)) else {
            return false;
        };
        crate::fuzzy::with_thread_scorer(|s| s.score_tail(&self.shared.query, &head, &tail))
            .is_some()
    }

    fn before_blocking(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        // nothing to send here: the gatherer does it on its own clock
        !self.shared.base.stopped.load(Relaxed)
    }

    fn entered(&self, _path: &Path) {
        self.shared
            .base
            .counts
            .scanned
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn failed(&self) {
        self.shared
            .base
            .counts
            .errors
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Search the disk for folders whose names match: the subtree of `home`
/// first, then each ancestor's (minus what was walked), up to the root.
/// Only matches are sent, in batches; within one subtree they come in no
/// fixed order (several threads walk it). Blocking: run it on a worker, and
/// never join that worker from the UI.
pub fn find(env: &FindEnv, send: FindSend) -> FindSummary {
    if env.folded.is_empty() {
        return FindSummary::default();
    }
    run_find(env, send, None)
}

/// What happened to a batch handed to a fuzzy search's receiver.
pub enum Delivery {
    Sent,
    /// The receiver has no room now: the batch comes back, to go later.
    Full(FindBatch),
    /// Nobody listens any more.
    Closed,
}

/// How a fuzzy search hands over its hits: it never blocks on this.
pub type FuzzySend = Arc<dyn Fn(FindBatch) -> Delivery + Send + Sync>;

/// What a fuzzy search looks for.
pub struct FuzzySpec {
    pub query: crate::fuzzy::Query,
    /// The folder the candidates' paths are below (the tree's root).
    pub root: PathBuf,
    /// How long hits are gathered before they go out ([`GATHER_PERIOD`]).
    pub gather: std::time::Duration,
}

/// [`find`] for a fuzzy query (`env.folded` is not used): each folder is
/// scored on the walking threads as its path below `spec.root`, and the
/// best `env.cap` are sent, each with its score. The walk goes to the end:
/// it cannot stop at the cap, as a better match may still come. The summary
/// counts every match (`found`), and `capped` says some were left out.
pub fn find_fuzzy(env: &FindEnv, spec: &FuzzySpec, send: FuzzySend) -> FindSummary {
    if spec.query.is_empty() {
        return FindSummary::default();
    }
    run_find(env, Arc::new(|_| true), Some((spec, send)))
}

fn run_find(env: &FindEnv, send: FindSend, fuzzy: Option<(&FuzzySpec, FuzzySend)>) -> FindSummary {
    use crate::pwalk::Flow;
    use std::sync::atomic::Ordering::Relaxed;
    let shared = Arc::new(FindShared {
        folded: env.folded.clone(),
        cap: env.cap,
        cancel: Arc::clone(&env.cancel),
        counts: Arc::clone(&env.counts),
        send,
        hits: Default::default(),
        pending: Default::default(),
        found: Default::default(),
        stopped: Default::default(),
    });
    let period = fuzzy.as_ref().map_or(GATHER_PERIOD, |(s, _)| s.gather);
    let fz = fuzzy.map(|(spec, send)| {
        Arc::new(FuzzyShared::new(
            Arc::clone(&shared),
            spec.query.clone(),
            spec.root.clone(),
            send,
        ))
    });
    // the gatherer hands over a fuzzy search's hits while it walks
    let mut gatherer = fz.as_ref().map(|f| Gatherer::start(Arc::clone(f), period));
    let flush = || match &fz {
        Some(f) => !matches!(f.try_flush(), Handed::Closed),
        None => shared.flush_now(),
    };
    // the allowed devices: the home folder's and its ancestors'
    let allowed = allowed_devices(&env.home, &env.home, env.device.as_ref());
    let rules = crate::pwalk::Rules {
        hidden: env.hidden,
        allowed,
        // asked about a folder in the spelling the rest of the program uses
        device: {
            let device = Arc::clone(&env.device);
            Arc::new(move |p: &Path| device(&crate::platform::exact(p)))
        },
        alias: {
            let alias = Arc::clone(&env.alias);
            Arc::new(move |p: &Path| alias(&crate::platform::exact(p)))
        },
        keep: crate::platform::walk_root(&env.home),
        away: env.away.clone(),
        link_away: crate::cloud::link_rule(crate::cloud::here()),
        ignore_away: None,
        cancel: Arc::clone(&env.cancel),
        threads: env.threads,
        files: false,
    };
    let mut prev: Option<PathBuf> = None;
    for root in env.home.ancestors() {
        // each folder on the way up is a candidate by its own name
        let own = root.file_name().map_or_else(
            || crate::platform::shown(root).into(),
            |n| n.to_string_lossy(),
        );
        let quit = match &fz {
            Some(f) => matches!(f.offer(root), Flow::Quit),
            None => name_matches(&own, &env.folded) && matches!(shared.hit(root), Flow::Quit),
        };
        if quit {
            break;
        }
        // reading `root` may block: its own match goes out first
        if !flush() {
            break;
        }
        let phase: Arc<dyn crate::pwalk::Visit> = match &fz {
            Some(f) => Arc::new(FuzzyPhase {
                shared: Arc::clone(f),
                prev: prev.clone(),
            }),
            None => Arc::new(FindPhase {
                shared: Arc::clone(&shared),
                prev: prev.clone(),
            }),
        };
        let root = crate::platform::walk_root(root);
        if !crate::pwalk::walk(&root, &rules, &phase) {
            break;
        }
        prev = Some(root);
    }
    // a fuzzy search ends by handing over what is left (waiting for room),
    // once its gatherer is done with what it took
    if let Some(g) = gatherer.as_mut() {
        g.stop();
    }
    if let Some(f) = &fz
        && !shared.stopped.load(Relaxed)
    {
        f.flush_final();
    }
    let found = shared.found.load(Relaxed);
    // a fuzzy walk is not ended by the cap: `capped` is only that some of
    // what matched is not kept
    let capped = if fz.is_some() {
        found > env.cap
    } else {
        found >= env.cap
    };
    let stopped = shared.stopped.load(Relaxed);
    let cancelled = (fz.is_some() || !capped) && (stopped || env.cancel.load(Relaxed));
    if !cancelled && !stopped {
        flush();
    }
    FindSummary {
        scanned: env.counts.scanned.load(Relaxed),
        errors: env.counts.errors.load(Relaxed),
        found,
        capped,
        cancelled: cancelled || (stopped && !capped),
    }
}

/// Columns of a row's mark and the space after it.
pub const MARK_W: usize = 4;

/// `│ `, `├─`, `└─` prefix of a row.
pub fn prefix(row: &Row) -> String {
    let mut s = String::new();
    // the root has no branch; levels below it draw their parents' lines
    for (i, last) in row.lasts.iter().enumerate() {
        let leaf = i + 1 == row.lasts.len();
        s.push_str(match (leaf, last) {
            (true, true) => "└─",
            (true, false) => "├─",
            (false, true) => "  ",
            (false, false) => "│ ",
        });
    }
    s
}

/// A folder's mark, [`MARK_W`] columns: `[+] ` closed, `[-] ` open, blank
/// for an open folder with nothing in it, ` →  ` for a link; with `icons`
/// the Nerd Font plus-square / minus-square (U+F0FE / U+F146) instead of the
/// brackets.
fn folder_mark(expanded: bool, link: bool, empty: bool, icons: bool) -> &'static str {
    match (link, expanded, empty, icons) {
        (true, ..) => " →  ",
        (_, true, true, _) => "    ",
        (_, true, false, false) => "[-] ",
        (_, false, _, false) => "[+] ",
        (_, true, false, true) => " \u{f146}  ",
        (_, false, _, true) => " \u{f0fe}  ",
    }
}

/// The text of a row: branch lines, the mark (see [`folder_mark`]), then
/// the name.
pub fn row_text(row: &Row, icons: bool) -> String {
    starred_row_text(row, icons, false)
}

/// [`row_text`] with the favorite mark before a folder's name.
fn starred_row_text(row: &Row, icons: bool, favorite: bool) -> String {
    let mark = match &row.kind {
        RowKind::Folder {
            expanded,
            link,
            empty,
        } => folder_mark(*expanded, *link, *empty, icons),
        RowKind::Loading => {
            return format!("{}{}", prefix(row), crate::i18n::t("읽는 중…", "Loading…"));
        }
        RowKind::Error(e) => {
            return format!(
                "{}{}",
                prefix(row),
                crate::tr!("읽을 수 없음: {e}", "Cannot read: {e}")
            );
        }
        RowKind::Heading(t) => return t.clone(),
        RowKind::Place => return format!("  {}", row.name),
    };
    let star = if favorite { MARK } else { "" };
    format!("{}{mark}{star}{}", prefix(row), row.name)
}

/// A place row in `w` columns: a plain path keeps its end (which tells
/// places apart), a labeled one keeps its start (the label).
fn place_text(row: &Row, w: usize) -> String {
    if row.labeled {
        crate::ui::fit_width(&row.name, w).trim_end().to_string()
    } else {
        crate::ui::tail_width(&row.name, w)
    }
}

/// What the bottom border says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintMode {
    Idle,
    /// As idle, with favorites or recent folders to change to.
    Lists,
    /// The cursor is on one of those.
    Place,
    /// An expand-all is running, `n` folders so far.
    Walking(usize),
    /// The search line is open.
    Search(Scope),
    /// The search line is open, fuzzy.
    Fuzzy(Scope),
    /// The tree of a server: no drives and no lists.
    Server,
    /// The search line of such a tree is open: only what was opened is
    /// searched. Is it fuzzy?
    ServerSearch(bool),
}

/// The first key bound to `action` in the tree, as text.
fn key_text(km: &crate::keymap::Keymap, action: crate::keymap::Action) -> Option<String> {
    km.keys_for(crate::keymap::Context::Tree, action)
        .first()
        .map(ToString::to_string)
}

/// The hint in the bottom border of a tree `cols` wide, with the keys as
/// configured. A narrow one leaves the less needed keys out.
pub fn hint(km: &crate::keymap::Keymap, mode: HintMode, cols: u16) -> String {
    use crate::keymap::Action;
    if let HintMode::Search(scope) | HintMode::Fuzzy(scope) = mode {
        let fuzzy = matches!(mode, HintMode::Fuzzy(_));
        return match (scope, fuzzy) {
            (Scope::Opened, false) => crate::i18n::t(
                "↑↓ 이전·다음 · Tab 전체 폴더 검색 · ⇧Tab 퍼지 · Enter 확정 · Esc 취소",
                "↑↓ prev·next · Tab search all · ⇧Tab fuzzy · Enter keep · Esc cancel",
            ),
            (Scope::All, false) => crate::i18n::t(
                "↑↓ 이전·다음 · Tab 열린 폴더만 · ⇧Tab 퍼지 · Enter 확정 · Esc 취소",
                "↑↓ prev·next · Tab opened only · ⇧Tab fuzzy · Enter keep · Esc cancel",
            ),
            (Scope::Opened, true) => crate::i18n::t(
                "↑↓ 이전·다음 · Tab 전체 폴더 검색 · ⇧Tab 퍼지 끄기 · Enter 확정 · Esc 취소",
                "↑↓ prev·next · Tab search all · ⇧Tab fuzzy off · Enter keep · Esc cancel",
            ),
            (Scope::All, true) => crate::i18n::t(
                "↑↓ 이전·다음 · Tab 열린 폴더만 · ⇧Tab 퍼지 끄기 · Enter 확정 · Esc 취소",
                "↑↓ prev·next · Tab opened only · ⇧Tab fuzzy off · Enter keep · Esc cancel",
            ),
        }
        .to_string();
    }
    if let HintMode::ServerSearch(fuzzy) = mode {
        return match fuzzy {
            false => crate::i18n::t(
                "↑↓ 이전·다음 · ⇧Tab 퍼지 · Enter 확정 · Esc 취소",
                "↑↓ prev·next · ⇧Tab fuzzy · Enter keep · Esc cancel",
            ),
            true => crate::i18n::t(
                "↑↓ 이전·다음 · ⇧Tab 퍼지 끄기 · Enter 확정 · Esc 취소",
                "↑↓ prev·next · ⇧Tab fuzzy off · Enter keep · Esc cancel",
            ),
        }
        .to_string();
    }
    if let HintMode::Walking(n) = mode {
        return crate::tr!(
            "펼치는 중… {n}개 · Esc 중단",
            "Expanding… {n} folders · Esc stop"
        );
    }
    let pair = (
        key_text(km, Action::ExpandAll),
        key_text(km, Action::CollapseAll),
    );
    let all = match pair {
        (Some(e), Some(c)) => Some((
            crate::tr!("{e} {c} 전체 펼침·접음", "{e} {c} all open·close"),
            crate::tr!("{e} {c} 모두", "{e} {c} all"),
        )),
        (Some(e), None) => Some((
            crate::tr!("{e} 전체 펼침", "{e} open all"),
            crate::tr!("{e} 펼침", "{e} open"),
        )),
        (None, Some(c)) => Some((
            crate::tr!("{c} 전체 접음", "{c} close all"),
            crate::tr!("{c} 접음", "{c} close"),
        )),
        (None, None) => None,
    };
    let (all, all_short) = all.unzip();
    let next = key_text(km, Action::SwitchPanel)
        .filter(|_| !matches!(mode, HintMode::Idle | HintMode::Server));
    if mode == HintMode::Place {
        let open = key_text(km, Action::Expand)
            .map(|k| if k == "Right" { "→".to_string() } else { k })
            .map(|k| crate::tr!("{k} 트리에서 열기", "{k} open in the tree"));
        let next = next.map(|k| crate::tr!("{k} 다음 칸", "{k} next box"));
        let enter = Some(crate::i18n::t("Enter 이동", "Enter go").to_string());
        let esc = Some(crate::i18n::t("Esc 취소", "Esc cancel").to_string());
        return longest(
            [
                [&open, &next, &enter, &esc],
                [&None, &next, &enter, &esc],
                [&None, &next, &None, &esc],
            ],
            cols,
        );
    }
    let next = next.map(|k| crate::tr!("{k} 즐겨찾기", "{k} favorites"));
    let arrows = Some(crate::i18n::t("←→ 접기·펼치기", "←→ collapse·expand").to_string());
    let up = key_text(km, Action::Parent).map(|k| crate::tr!("{k} 위로", "{k} up"));
    let top = key_text(km, Action::Home).map(|k| crate::tr!("{k} 최상위", "{k} top"));
    let drives = key_text(km, Action::Locations).filter(|_| mode != HintMode::Server);
    let drives = drives.map(|k| crate::tr!("{k} 드라이브", "{k} drives"));
    let search = key_text(km, Action::Search).map(|k| crate::tr!("{k} 검색", "{k} search"));
    let enter = Some(crate::i18n::t("Enter 이동", "Enter go").to_string());
    let esc = Some(crate::i18n::t("Esc 취소", "Esc cancel").to_string());
    // the longest of these that fits between the corners; the ways up stay
    // longest
    longest(
        [
            [
                &next, &arrows, &up, &top, &drives, &all, &search, &enter, &esc,
            ],
            [
                &next, &arrows, &up, &top, &drives, &all_short, &search, &enter, &esc,
            ],
            [
                &next, &arrows, &up, &top, &drives, &all_short, &search, &None, &esc,
            ],
            [
                &next, &arrows, &up, &top, &None, &all_short, &search, &None, &esc,
            ],
            [&next, &None, &up, &top, &None, &None, &search, &enter, &esc],
            [&next, &None, &up, &top, &None, &None, &None, &None, &esc],
            [&None, &None, &up, &top, &None, &None, &None, &None, &esc],
            [&None, &None, &None, &top, &None, &None, &None, &None, &esc],
        ],
        cols,
    )
}

/// The first of `forms` that fits between the corners of a frame `cols` wide,
/// or else the last.
fn longest<const N: usize, const M: usize>(forms: [[&Option<String>; N]; M], cols: u16) -> String {
    let forms = forms.map(|f| {
        f.into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join(" · ")
    });
    let room = usize::from(cols).saturating_sub(4);
    let fits = |f: &&String| unicode_width::UnicodeWidthStr::width(f.as_str()) <= room;
    let last = forms.len() - 1;
    forms.iter().find(fits).unwrap_or(&forms[last]).clone()
}

/// The note under the search when nothing matches in the opened folders:
/// the scope key (not on a server), and the key that opens them all, if
/// there is one.
pub fn no_match_note(km: &crate::keymap::Keymap, server: bool) -> String {
    let all = key_text(km, crate::keymap::Action::ExpandAll);
    if server {
        let only = crate::i18n::t(
            "일치 없음. 펼친 폴더만 검색 중",
            "No match; only opened folders are searched",
        );
        return match all {
            Some(k) => crate::tr!("{only} · `{k}`: 모두 펼침", "{only}. `{k}`: open all"),
            None => only.to_string(),
        };
    }
    match all {
        Some(k) => crate::tr!(
            "일치 없음. 열린 폴더만 검색 중 · Tab: 전체 폴더, `{k}`: 모두 펼침",
            "No match; only opened folders are searched. Tab: all folders, `{k}`: open all"
        ),
        None => crate::i18n::t(
            "일치 없음. 열린 폴더만 검색 중 · Tab: 전체 폴더",
            "No match; only opened folders are searched. Tab: all folders",
        )
        .to_string(),
    }
}

/// How a whole-disk search is doing, for the search line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FindProgress {
    /// Waiting out the typing pause, or walking.
    pub searching: bool,
    pub scanned: usize,
    /// Folders that could not be read.
    pub skipped: usize,
    /// The worker died before it finished.
    pub failed: bool,
}

/// The right side of the search line: the scope, `3/12` (a `+` while the
/// walk still looks), and the walk's state.
pub fn search_count(
    scope: Scope,
    query_empty: bool,
    pos: usize,
    total: usize,
    find: FindProgress,
) -> String {
    search_count_mode(scope, false, query_empty, pos, total, find)
}

/// [`search_count`], with the tag naming fuzzy matching when it is on.
pub fn search_count_mode(
    scope: Scope,
    fuzzy: bool,
    query_empty: bool,
    pos: usize,
    total: usize,
    find: FindProgress,
) -> String {
    let tag = match (scope, fuzzy) {
        (Scope::Opened, false) => crate::i18n::t("[열린 폴더]", "[opened]"),
        (Scope::All, false) => crate::i18n::t("[전체]", "[all]"),
        (Scope::Opened, true) => crate::i18n::t("[열린 폴더·퍼지]", "[opened·fuzzy]"),
        (Scope::All, true) => crate::i18n::t("[전체·퍼지]", "[all·fuzzy]"),
    };
    if query_empty {
        return tag.to_string();
    }
    let mut out = format!("{tag} ");
    out.push_str(&if total == 0 {
        "0".to_string()
    } else {
        format!("{pos}/{total}")
    });
    if scope == Scope::All {
        let n = find.scanned;
        if find.failed {
            out.push_str(&crate::tr!(" · 중단됨 {n}", " · stopped {n}"));
        } else if find.searching {
            out.push('+');
            out.push_str(&crate::tr!(" · 찾는 중 {n}", " · searching {n}"));
        } else {
            out.push_str(&crate::tr!(" · 완료 {n}", " · done {n}"));
        }
        let k = find.skipped;
        if k > 0 {
            out.push_str(&crate::tr!(" · 읽지 못함 {k}", " · skipped {k}"));
        }
    }
    out
}

/// The search line: `/query`, and on its right the match count.
#[derive(Debug, Clone, Default)]
pub struct SearchLine {
    pub query: String,
    /// The caret, as a char index.
    pub caret: usize,
    pub count: String,
    /// A walk is still looking (the list of matches says so while empty).
    pub searching: bool,
}

/// Lines under the tree: a message, and the search line below it.
#[derive(Debug, Clone, Default)]
pub struct Footer {
    pub note: Option<String>,
    pub search: Option<SearchLine>,
}

/// The most columns the count may take on a line `width` wide: half of it, or
/// all but 21 columns (room for the query) when that is more.
fn count_budget(width: usize) -> usize {
    (width / 2).max(width.saturating_sub(21))
}

/// The matches of a search beside the tree: a divider, a title, and a row
/// each (see [`hit_line`]) for the part of the list that shows. `searching`:
/// a walk is still looking.
fn render_hits(
    frame: &mut ratatui::Frame,
    area: ratatui::layout::Rect,
    tree: &mut TreeView,
    theme: &crate::theme::Theme,
    searching: bool,
) {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::{Block, Borders, Paragraph};
    use unicode_width::UnicodeWidthStr;
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let w = inner.width as usize;
    let win = tree.hit_window(inner.height as usize - 1);
    let mut lines = vec![Line::styled(
        crate::ui::fit_width(&hits_title(win.current, win.total), w),
        base.fg(theme.title).add_modifier(Modifier::BOLD),
    )];
    if win.total == 0 {
        let note = if searching {
            crate::i18n::t("찾는 중…", "Searching…")
        } else {
            crate::i18n::t("없음", "None")
        };
        lines.push(Line::styled(note, base.fg(theme.hidden)));
    }
    // (the home of this computer is no folder of a server)
    let home = dirs::home_dir().filter(|_| !tree.is_on_server());
    for (k, path) in win.paths.iter().enumerate() {
        if path.as_os_str().is_empty() {
            lines.push(Line::raw(""));
            continue;
        }
        let favorite = tree.favorites.contains(path);
        let mark = if favorite { MARK } else { "" };
        let (name, dir) = hit_line(path, home.as_deref(), w.saturating_sub(mark.width()));
        let name = format!("{mark}{name}");
        if win.current == Some(win.top + k) {
            let text = if dir.is_empty() {
                name
            } else {
                format!("{name}  {dir}")
            };
            lines.push(Line::styled(
                crate::ui::fit_width(&text, w),
                Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg),
            ));
        } else {
            let color = if favorite { theme.favorite } else { theme.dir };
            let mut spans = vec![Span::styled(name, base.fg(color))];
            if !dir.is_empty() {
                spans.push(Span::styled(format!("  {dir}"), base.fg(theme.hidden)));
            }
            lines.push(Line::from(spans));
        }
    }
    frame.render_widget(Paragraph::new(lines).style(base), inner);
}

/// Full-screen tree with `hint` in the bottom border.
pub fn render(
    frame: &mut ratatui::Frame,
    tree: &mut TreeView,
    theme: &crate::theme::Theme,
    hint: &str,
    icons: bool,
    footer: &Footer,
) {
    use ratatui::style::Style;
    use ratatui::widgets::{Block, Borders};
    if boxes::render(frame, tree, theme, hint, icons, footer) {
        return;
    }
    let area = frame.area();
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    let title = tree.title();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border_active).bg(theme.bg))
        .title(format!(" {title} "))
        .title_bottom(format!(" {hint} "))
        .style(base);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    render_inside(frame, inner, tree, theme, icons, footer);
}

/// The rows, and below them the search and its message. Without boxes the
/// places are the first of the rows.
fn render_inside(
    frame: &mut ratatui::Frame,
    mut inner: ratatui::layout::Rect,
    tree: &mut TreeView,
    theme: &crate::theme::Theme,
    icons: bool,
    footer: &Footer,
) {
    use ratatui::layout::Rect;
    use ratatui::style::Style;
    use ratatui::text::Line;
    use ratatui::widgets::Paragraph;
    let base = Style::default().fg(theme.fg).bg(theme.bg);
    // the search line takes the last line and its message the one above,
    // when there is room beside the tree
    let room = |inner: &ratatui::layout::Rect| inner.height > 1;
    if let Some(sl) = footer.search.as_ref().filter(|_| room(&inner)) {
        let line = ratatui::layout::Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);
        inner.height -= 1;
        let count = format!(" {}", sl.count);
        let count_w = if sl.count.is_empty() {
            0
        } else {
            unicode_width::UnicodeWidthStr::width(count.as_str())
                .min(count_budget(line.width as usize))
        } as u16;
        let label = Rect::new(line.x, line.y, line.width.min(1), 1);
        let input_w = line.width.saturating_sub(1 + count_w);
        let input = Rect::new(line.x + label.width, line.y, input_w, 1);
        frame.render_widget(Paragraph::new("/").style(base.fg(theme.title)), label);
        frame.render_widget(
            Paragraph::new(crate::dialog::input_line(
                &sl.query,
                sl.caret,
                input_w as usize,
                base,
            ))
            .style(base),
            input,
        );
        if count_w > 0 {
            let at = Rect::new(line.x + line.width - count_w, line.y, count_w, 1);
            let text = crate::ui::fit_width(&count, count_w as usize);
            frame.render_widget(Paragraph::new(text).style(base.fg(theme.hidden)), at);
        }
    }
    if let Some(note) = footer.note.as_deref().filter(|_| room(&inner)) {
        let line = Rect::new(inner.x, inner.y + inner.height - 1, inner.width, 1);
        inner.height -= 1;
        let text = crate::ui::fit_width(note, inner.width as usize);
        frame.render_widget(
            Paragraph::new(Line::styled(text, base.fg(theme.title))).style(base),
            line,
        );
    }
    // a search with a query: the matches take the right half
    if tree.search_split()
        && inner.height > 0
        && let Some((left, right)) = split_widths(inner.width as usize)
    {
        let list = Rect::new(inner.x + left as u16, inner.y, right as u16, inner.height);
        inner.width = left as u16;
        let searching = footer.search.as_ref().is_some_and(|s| s.searching);
        render_hits(frame, list, tree, theme, searching);
    }
    let rows = tree.rows();
    let h = inner.height as usize;
    let first = if tree.boxed { tree.places.len() } else { 0 };
    let here = !tree.boxed || tree.on_place.is_none();
    let cur = match here {
        true => tree.cursor_index(&rows),
        // (where the cursor comes back to)
        false => folder_index(&rows, &tree.cursor, tree.is_on_server()).unwrap_or(first),
    };
    let above = tree.scroll.saturating_sub(first);
    tree.scroll = first + crate::ui::visible_offset(cur - first, above, h);
    let stops = |i: usize| matches!(rows[i].kind, RowKind::Folder { .. } | RowKind::Place);
    if tree.boxed {
        spots::note(inner, spots::Spot::Turns);
        for (y, i) in (inner.y..inner.bottom()).zip(tree.scroll..rows.len()) {
            if stops(i) {
                let row = Rect::new(inner.x, y, inner.width, 1);
                spots::note(row, spots::Spot::Pick(i));
            }
        }
    } else {
        spots::note_stops(inner, tree.scroll, cur, rows.len(), stops);
    }
    let w = inner.width as usize;
    let cursor_style = Style::default().fg(theme.cursor_fg).bg(theme.cursor_bg);
    let mut folder_cursor: Option<(usize, usize, usize, Style)> = None;
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .skip(tree.scroll)
        .take(h)
        .enumerate()
        .map(|(vis_y, (i, r))| {
            let folder = matches!(r.kind, RowKind::Folder { .. } | RowKind::Place);
            let favorite = folder && tree.favorites.contains(&r.path);
            // a place keeps the end of its path, which tells them apart
            let text = match r.kind {
                // the mark takes the indent of a place
                RowKind::Place => {
                    let indent = if favorite {
                        format!("{MARK} ")
                    } else {
                        "  ".to_string()
                    };
                    format!("{indent}{}", place_text(r, w.saturating_sub(2)))
                }
                _ => starred_row_text(r, icons, favorite),
            };
            let fitted = crate::ui::fit_width(&text, w);
            let row_style = if favorite && fitted.contains(MARK) {
                base.fg(theme.favorite)
            } else {
                match r.kind {
                    RowKind::Folder { link: true, .. } => base.fg(theme.symlink),
                    RowKind::Folder { .. } if r.path == tree.start => base.fg(theme.title),
                    RowKind::Folder { .. } => base.fg(theme.dir),
                    RowKind::Loading => base.fg(theme.hidden),
                    RowKind::Error(_) => base.fg(theme.error),
                    RowKind::Heading(_) => base
                        .fg(theme.title)
                        .add_modifier(ratatui::style::Modifier::BOLD),
                    RowKind::Place => base.fg(theme.dir),
                }
            };
            if i == cur && here {
                if let RowKind::Folder {
                    expanded,
                    link,
                    empty,
                } = r.kind
                {
                    use unicode_width::UnicodeWidthStr;
                    let lead_w =
                        prefix(r).width() + folder_mark(expanded, link, empty, icons).width();
                    let star_w = if favorite { MARK.width() } else { 0 };
                    let label_w = star_w + r.name.width();
                    folder_cursor = Some((vis_y, lead_w, label_w, cursor_style));
                    Line::styled(fitted, row_style)
                } else {
                    Line::styled(fitted, cursor_style)
                }
            } else if i == cur && !here && tree.boxed {
                if let RowKind::Folder {
                    expanded,
                    link,
                    empty,
                } = r.kind
                {
                    use ratatui::style::Modifier;
                    use unicode_width::UnicodeWidthStr;
                    let lead_w =
                        prefix(r).width() + folder_mark(expanded, link, empty, icons).width();
                    let star_w = if favorite { MARK.width() } else { 0 };
                    let label_w = star_w + r.name.width();
                    let inactive = row_style
                        .fg(theme.title)
                        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
                    folder_cursor = Some((vis_y, lead_w, label_w, inactive));
                }
                Line::styled(fitted, row_style)
            } else {
                Line::styled(fitted, row_style)
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).style(base), inner);
    if w > 0
        && h > 0
        && let Some((vis_y, lead_w, label_w, style)) = folder_cursor
    {
        let start = lead_w.min(w - 1);
        let end = (lead_w + label_w).clamp(start + 1, w);
        frame.buffer_mut().set_style(
            Rect::new(
                inner.x + start as u16,
                inner.y + vis_y as u16,
                (end - start) as u16,
                1,
            ),
            style,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(mut v: Vec<Sub>) -> Result<Vec<Sub>, String> {
        sort_subs(&mut v);
        Ok(v)
    }

    fn sub(parent: &str, name: &str) -> Sub {
        Sub {
            name: name.into(),
            path: Path::new(parent).join(name),
            link: false,
        }
    }

    /// `/`, `/home`, `/home/me` loaded; cursor on /home/me.
    fn tree() -> TreeView {
        let mut t = TreeView::new(Path::new("/home/me"));
        let mut want = t.wanted();
        want.sort();
        assert_eq!(want, ["/", "/home", "/home/me"].map(PathBuf::from));
        t.loaded(
            Path::new("/"),
            sorted(vec![sub("/", "usr"), sub("/", "home")]),
        );
        t.loaded(
            Path::new("/home"),
            Ok(vec![sub("/home", "me"), sub("/home", "공유 폴더")]),
        );
        t.loaded(Path::new("/home/me"), sorted(vec![sub("/home/me", "src")]));
        t
    }

    fn names(t: &TreeView) -> Vec<String> {
        t.rows()
            .iter()
            .map(|r| format!("{}{}", "  ".repeat(r.depth), r.name))
            .collect()
    }

    #[test]
    fn opens_along_the_start_folder_with_the_cursor_on_it() {
        let t = tree();
        assert_eq!(
            names(&t),
            [
                "/",
                "  home",
                "    me",
                "      src",
                "    공유 폴더",
                "  usr"
            ]
        );
        let rows = t.rows();
        assert_eq!(rows[t.cursor_index(&rows)].path, Path::new("/home/me"));
        assert_eq!(
            rows[4].lasts,
            [false, true],
            "home is not the last under /, 공유 폴더 is the last under home"
        );
    }

    #[test]
    fn moving_skips_placeholders_and_stays_in_bounds() {
        let mut t = TreeView::new(Path::new("/a"));
        t.wanted();
        t.loaded(Path::new("/"), sorted(vec![sub("/", "a"), sub("/", "b")]));
        // /a is still loading: its placeholder row is not a stop
        assert!(matches!(t.rows()[2].kind, RowKind::Loading));
        t.move_by(1);
        assert_eq!(t.cursor(), Path::new("/b"));
        t.move_by(5);
        assert_eq!(t.cursor(), Path::new("/b"));
        t.home();
        assert_eq!(t.cursor(), Path::new("/"));
        t.move_by(-3);
        assert_eq!(t.cursor(), Path::new("/"));
        t.end();
        assert_eq!(t.cursor(), Path::new("/b"));
    }

    #[test]
    fn expand_reads_once_and_collapse_goes_up_when_closed() {
        let mut t = tree();
        t.move_by(1); // src
        assert_eq!(t.cursor(), Path::new("/home/me/src"));
        assert_eq!(t.expand(), [PathBuf::from("/home/me/src")]);
        assert!(t.expand().is_empty(), "already being read");
        t.loaded(Path::new("/home/me/src"), sorted(vec![]));
        assert!(names(&t).contains(&"      src".to_string()));
        t.collapse(); // closes src
        assert!(t.expand() == [PathBuf::from("/home/me/src")], "read afresh");
        t.collapse();
        t.collapse(); // src closed: up to me
        assert_eq!(t.cursor(), Path::new("/home/me"));
        t.collapse(); // me open: closes it
        assert!(!names(&t).contains(&"      src".to_string()));
        t.collapse();
        assert_eq!(t.cursor(), Path::new("/home"));
    }

    #[test]
    fn links_and_unreadable_folders() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        let mut l = sub("/", "loop");
        l.link = true;
        t.loaded(Path::new("/"), sorted(vec![l, sub("/", "locked")]));
        t.move_by(1); // locked (sorted first)
        assert_eq!(t.cursor(), Path::new("/locked"));
        t.move_by(1);
        assert_eq!(t.cursor(), Path::new("/loop"));
        assert!(t.expand().is_empty(), "a link is never expanded");
        t.move_by(-1);
        assert_eq!(t.expand(), [PathBuf::from("/locked")]);
        t.loaded(Path::new("/locked"), Err("permission denied".into()));
        let rows = t.rows();
        assert_eq!(rows[2].kind, RowKind::Error("permission denied".into()));
    }

    #[test]
    fn rows_draw_branches_marks_and_placeholders() {
        let mut t = tree();
        t.move_by(1);
        t.expand(); // src: loading
        let text: Vec<String> = t.rows().iter().map(|r| row_text(r, false)).collect();
        assert_eq!(
            text,
            [
                "[-] /",
                "├─[-] home",
                "│ ├─[-] me",
                "│ │ └─[-] src",
                "│ │   └─읽는 중…",
                "│ └─[+] 공유 폴더",
                "└─[+] usr",
            ]
        );
    }

    fn folder(expanded: bool, link: bool, empty: bool) -> Row {
        Row {
            path: PathBuf::from("/x"),
            name: "x".into(),
            depth: 1,
            kind: RowKind::Folder {
                expanded,
                link,
                empty,
            },
            labeled: false,
            lasts: vec![true],
        }
    }

    #[test]
    fn marks_are_ascii_boxes_or_nerd_squares_of_one_width() {
        use unicode_width::UnicodeWidthStr;
        let cases = [
            (folder(false, false, false), "[+] ", " \u{f0fe}  "),
            (folder(true, false, false), "[-] ", " \u{f146}  "),
            (folder(true, false, true), "    ", "    "),
            (folder(false, true, false), " →  ", " →  "),
        ];
        for (row, ascii, nerd) in cases {
            assert_eq!(row_text(&row, false), format!("└─{ascii}x"), "{row:?}");
            assert_eq!(row_text(&row, true), format!("└─{nerd}x"), "{row:?}");
            assert_eq!(UnicodeWidthStr::width(ascii), MARK_W);
            assert_eq!(UnicodeWidthStr::width(nerd), MARK_W);
        }
    }

    #[test]
    fn an_open_folder_listed_empty_has_a_blank_mark_but_a_closed_one_does_not() {
        let mut t = tree();
        t.move_by(1); // src
        let w = t.expand();
        // still loading: open
        let text: Vec<String> = t.rows().iter().map(|r| row_text(r, false)).collect();
        assert!(text.iter().any(|l| l.ends_with("[-] src")), "{text:?}");
        t.loaded(&w[0], Ok(vec![]));
        let text: Vec<String> = t.rows().iter().map(|r| row_text(r, false)).collect();
        assert!(text.iter().any(|l| l.ends_with("└─    src")), "{text:?}");
        // an unreadable one keeps its minus (the error row is under it)
        let w = t.expand();
        assert!(w.is_empty());
        t.loaded(&PathBuf::from("/home/me/src"), Err("denied".into()));
        let text: Vec<String> = t.rows().iter().map(|r| row_text(r, false)).collect();
        assert!(text.iter().any(|l| l.ends_with("[-] src")), "{text:?}");
    }

    #[test]
    fn real_subdirs_skip_files_and_hidden_ones_and_mark_links() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("한글 폴더")).unwrap();
        std::fs::create_dir(t.path().join(".hidden")).unwrap();
        std::fs::write(t.path().join("file.txt"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(t.path().join("한글 폴더"), t.path().join("link")).unwrap();
        let mut got = read_subdirs(t.path(), false).unwrap();
        got.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<(&str, bool)> = got.iter().map(|s| (s.name.as_str(), s.link)).collect();
        if cfg!(unix) {
            assert_eq!(names, [("link", true), ("한글 폴더", false)]);
        } else {
            assert_eq!(names, [("한글 폴더", false)]);
        }
        assert!(
            read_subdirs(t.path(), true)
                .unwrap()
                .iter()
                .any(|s| s.name == ".hidden")
        );
        assert!(read_subdirs(&t.path().join("missing"), false).is_err());
    }

    #[test]
    fn a_hidden_folder_on_the_way_to_the_start_is_shown() {
        let mut t = TreeView::new(Path::new("/home/.config/app"));
        t.wanted();
        t.loaded(Path::new("/"), sorted(vec![sub("/", "home")]));
        t.loaded(Path::new("/home"), sorted(vec![sub("/home", "docs")]));
        t.loaded(
            Path::new("/home/.config"),
            Ok(vec![sub("/home/.config", "app")]),
        );
        t.loaded(Path::new("/home/.config/app"), sorted(vec![]));
        assert_eq!(
            names(&t),
            ["/", "  home", "    .config", "      app", "    docs"]
        );
        let rows = t.rows();
        assert_eq!(
            rows[t.cursor_index(&rows)].path,
            Path::new("/home/.config/app")
        );
    }

    /// `/` with `home` (me, 공유 폴더) and `usr`, all open and read, plus
    /// `/homework` open beside `/home`; the cursor on `/home`.
    fn deep() -> TreeView {
        let mut t = TreeView::new(Path::new("/home/me"));
        t.wanted();
        t.loaded(
            Path::new("/"),
            sorted(vec![
                sub("/", "home"),
                sub("/", "homework"),
                sub("/", "usr"),
            ]),
        );
        t.loaded(
            Path::new("/home"),
            sorted(vec![sub("/home", "me"), sub("/home", "공유 폴더")]),
        );
        t.loaded(Path::new("/home/me"), sorted(vec![sub("/home/me", "src")]));
        for dir in ["/home/me/src", "/homework", "/usr"] {
            t.cursor = PathBuf::from(dir);
            let w = t.expand();
            assert_eq!(w, [PathBuf::from(dir)]);
        }
        t.loaded(
            Path::new("/home/me/src"),
            sorted(vec![sub("/home/me/src", "deep")]),
        );
        t.loaded(Path::new("/homework"), sorted(vec![sub("/homework", "a")]));
        t.loaded(Path::new("/usr"), sorted(vec![sub("/usr", "lib")]));
        t.cursor = PathBuf::from("/home");
        t
    }

    #[test]
    fn all_acts_on_a_real_folder_only() {
        let mut t = deep();
        assert_eq!(t.all_target(), Some(PathBuf::from("/home")));
        // a link
        let mut l = sub("/usr", "loop");
        l.link = true;
        t.loaded(Path::new("/usr"), Ok(vec![l]));
        t.cursor = PathBuf::from("/usr/loop");
        assert_eq!(t.all_target(), None);
        assert_eq!(t.collapse_all(), None);
        // a favorite
        t.set_places(&[(PathBuf::from("/home"), None)], &[]);
        t.move_by(-100);
        assert_eq!(t.shown(), Path::new("/home"));
        assert_eq!(t.all_target(), None, "a place row");
        assert_eq!(t.collapse_all(), None);
    }

    #[test]
    fn collapse_all_forgets_the_subtree_and_a_new_expand_shows_one_level() {
        let mut t = deep();
        assert_eq!(t.collapse_all(), Some(PathBuf::from("/home")));
        for gone in ["/home", "/home/me", "/home/me/src"] {
            assert!(!t.is_expanded(Path::new(gone)), "{gone}");
        }
        assert!(t.is_expanded(Path::new("/usr")), "elsewhere stays open");
        assert!(
            t.is_expanded(Path::new("/homework")),
            "a name that only starts the same is not below"
        );
        assert_eq!(t.cursor(), Path::new("/home"));
        let text: Vec<String> = t.rows().iter().map(|r| row_text(r, false)).collect();
        assert!(text.iter().any(|l| l.ends_with("[+] home")), "{text:?}");
        assert!(!text.iter().any(|l| l.ends_with(" me")), "{text:?}");
        assert_eq!(t.expand(), [PathBuf::from("/home")]);
        t.loaded(
            Path::new("/home"),
            sorted(vec![sub("/home", "me"), sub("/home", "공유 폴더")]),
        );
        let text: Vec<String> = t.rows().iter().map(|r| row_text(r, false)).collect();
        assert!(
            text.iter().any(|l| l.ends_with("[+] me")),
            "one level: {text:?}"
        );
        assert!(!text.iter().any(|l| l.ends_with("src")), "{text:?}");
        // the cursor that sat deep below goes to the folder
        let mut t = deep();
        t.cursor = PathBuf::from("/home/me/src/deep/unlisted");
        assert_eq!(t.all_target(), Some(PathBuf::from("/home/me/src/deep")));
        t.collapse_all();
        assert_eq!(t.cursor(), Path::new("/home/me/src/deep"));
        assert!(t.is_expanded(Path::new("/home/me/src")), "above it stays");
    }

    #[test]
    fn a_walk_opens_what_it_read_and_leaves_the_rest_closed() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(Path::new("/"), sorted(vec![sub("/", "a"), sub("/", "b")]));
        t.walk_begin();
        let n = t.walk_apply(vec![
            (PathBuf::from("/a"), sorted(vec![sub("/a", "x")])),
            (PathBuf::from("/a/x"), Ok(vec![])),
        ]);
        assert_eq!(n, 2);
        t.walk_end();
        let text: Vec<String> = t.rows().iter().map(|r| row_text(r, false)).collect();
        assert_eq!(
            text,
            ["[-] /", "├─[-] a", "│ └─    x", "└─[+] b"],
            "x is open and empty, b was never read"
        );
        // a folder that could not be read shows the error and is not "Loading"
        t.walk_apply(vec![(PathBuf::from("/b"), Err("denied".into()))]);
        let kinds: Vec<RowKind> = t.rows().iter().map(|r| r.kind.clone()).collect();
        assert!(
            kinds.contains(&RowKind::Error("denied".into())),
            "{kinds:?}"
        );
        assert!(!kinds.contains(&RowKind::Loading));
    }

    #[test]
    fn a_folder_the_user_closed_during_a_walk_stays_closed() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(Path::new("/"), sorted(vec![sub("/", "a"), sub("/", "b")]));
        t.walk_begin();
        t.walk_apply(vec![(PathBuf::from("/a"), sorted(vec![sub("/a", "x")]))]);
        t.cursor = PathBuf::from("/a");
        t.collapse(); // the user closes a
        let n = t.walk_apply(vec![
            (PathBuf::from("/a/x"), Ok(vec![])),
            (PathBuf::from("/a"), sorted(vec![sub("/a", "x")])),
            (PathBuf::from("/b"), Ok(vec![])),
        ]);
        assert_eq!(n, 1, "only b");
        assert!(!t.is_expanded(Path::new("/a")));
        assert!(!t.is_expanded(Path::new("/a/x")));
        assert!(t.is_expanded(Path::new("/b")));
        // opening it again by hand works, and the walk may fill it then
        assert_eq!(t.expand(), [PathBuf::from("/a")]);
        assert_eq!(t.walk_apply(vec![(PathBuf::from("/a"), Ok(vec![]))]), 1);
        // a collapse-all counts as well
        t.cursor = PathBuf::from("/b");
        t.collapse_all();
        assert_eq!(t.walk_apply(vec![(PathBuf::from("/b"), Ok(vec![]))]), 0);
        // after the walk the memory is gone
        t.walk_end();
        assert_eq!(t.walk_apply(vec![(PathBuf::from("/b"), Ok(vec![]))]), 1);
    }

    #[test]
    fn applying_walk_batches_builds_no_rows_until_they_are_wanted() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        let top: Vec<Sub> = (0..200).map(|i| sub("/", &format!("d{i:03}"))).collect();
        t.loaded(Path::new("/"), Ok(top));
        let _ = t.rows();
        let built = t.row_builds();
        t.walk_begin();
        for chunk in 0..20 {
            let batch: Vec<Listing> = (0..10)
                .map(|i| {
                    let d = format!("/d{:03}", chunk * 10 + i);
                    (PathBuf::from(d.clone()), Ok(vec![sub(&d, "child")]))
                })
                .collect();
            assert_eq!(t.walk_apply(batch), 10);
        }
        assert_eq!(t.row_builds(), built, "applying reads and builds nothing");
        assert_eq!(t.rows().len(), 1 + 200 + 200);
        assert_eq!(t.row_builds(), built + 1, "one build for the whole lot");
    }

    #[test]
    fn expand_asks_for_the_cursor_folder_only() {
        // /, /home and /home/me are open but nothing was read yet; only /
        // is shown, so it is what the cursor is on
        let mut t = TreeView::new(Path::new("/home/me"));
        assert_eq!(t.expand(), [PathBuf::from("/")]);
        assert!(t.expand().is_empty(), "already being read");
    }

    #[test]
    fn the_cursor_row_falls_back_to_the_deepest_shown_ancestor_in_one_pass() {
        let mut t = deep();
        t.cursor = PathBuf::from("/home/me/src/deep/never/shown");
        let rows = t.rows();
        assert_eq!(
            rows[t.cursor_index(&rows)].path,
            Path::new("/home/me/src/deep")
        );
        t.cursor = PathBuf::from("/homeless/x");
        let rows = t.rows();
        assert_eq!(rows[t.cursor_index(&rows)].path, Path::new("/"));
    }

    use std::sync::atomic::{AtomicBool, Ordering};

    /// A fake disk: folder -> subfolders (`name` or `name>` for a link).
    fn disk(spec: &[(&str, &[&str])]) -> HashMap<PathBuf, Vec<Sub>> {
        spec.iter()
            .map(|(dir, subs)| {
                let list = subs
                    .iter()
                    .map(|n| {
                        let link = n.ends_with('>');
                        let name = n.trim_end_matches('>');
                        Sub {
                            name: name.into(),
                            path: Path::new(dir).join(name),
                            link,
                        }
                    })
                    .collect();
                (PathBuf::from(dir), list)
            })
            .collect()
    }

    fn run_walk(
        disk: &HashMap<PathBuf, Vec<Sub>>,
        cap: usize,
        device: &dyn Fn(&Path) -> Option<u64>,
    ) -> (Vec<Vec<Listing>>, WalkSummary) {
        let cancel = AtomicBool::new(false);
        let reader = |p: &Path, _h: bool| {
            disk.get(p)
                .cloned()
                .ok_or_else(|| format!("no such folder {}", p.display()))
        };
        let env = WalkEnv {
            hidden: false,
            reader: &reader,
            device,
            cancel: &cancel,
            cap,
            home: Path::new("/r"),
            alias: &no_alias,
            max_listed: usize::MAX,
        };
        let mut batches = Vec::new();
        let sum = walk(Path::new("/r"), &env, &mut |b| {
            batches.push(b);
            true
        });
        (batches, sum)
    }

    fn dirs(batches: &[Vec<Listing>]) -> Vec<String> {
        batches
            .iter()
            .flatten()
            .map(|(d, _)| d.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn a_walk_reads_every_folder_level_by_level() {
        let d = disk(&[
            ("/r", &["a", "b"]),
            ("/r/a", &["x"]),
            ("/r/b", &[]),
            ("/r/a/x", &["y"]),
            ("/r/a/x/y", &[]),
        ]);
        let (batches, sum) = run_walk(&d, 100, &|_| Some(1));
        assert_eq!(dirs(&batches), ["/r", "/r/a", "/r/b", "/r/a/x", "/r/a/x/y"]);
        assert_eq!(
            sum,
            WalkSummary {
                folders: 5,
                capped: false,
                listed_limit: false,
                cancelled: false
            }
        );
        assert!(batches.iter().flatten().all(|(_, r)| r.is_ok()));
    }

    #[test]
    fn a_walk_does_not_follow_links_or_cross_devices() {
        let d = disk(&[
            ("/r", &["a", "loop>", "mnt"]),
            ("/r/a", &[]),
            ("/r/loop", &["never"]),
            ("/r/mnt", &["never"]),
        ]);
        let dev = |p: &Path| Some(if p.starts_with("/r/mnt") { 2 } else { 1 });
        let (batches, sum) = run_walk(&d, 100, &dev);
        assert_eq!(dirs(&batches), ["/r", "/r/a"]);
        assert_eq!(sum.folders, 2);
        // the other device's folder is still a row of /r's listing
        let names: Vec<&str> = match &batches[0][0].1 {
            Ok(v) => v.iter().map(|s| s.name.as_str()).collect(),
            Err(e) => panic!("{e}"),
        };
        assert_eq!(names, ["a", "loop", "mnt"]);
        // where devices are unknown nothing is skipped
        let (batches, _) = run_walk(&d, 100, &|_| None);
        assert_eq!(dirs(&batches), ["/r", "/r/a", "/r/mnt", "/r/mnt/never"]);
    }

    #[test]
    fn an_unreadable_folder_is_sent_as_its_error_and_the_walk_goes_on() {
        let d = disk(&[("/r", &["gone", "ok"]), ("/r/ok", &["z"]), ("/r/ok/z", &[])]);
        let (batches, sum) = run_walk(&d, 100, &|_| Some(1));
        assert_eq!(dirs(&batches), ["/r", "/r/gone", "/r/ok", "/r/ok/z"]);
        let flat: Vec<&Listing> = batches.iter().flatten().collect();
        assert!(flat[1].1.as_ref().is_err_and(|e| e.contains("no such")));
        assert_eq!(sum.folders, 4);
    }

    #[test]
    fn a_walk_stops_at_the_cap_and_says_so() {
        let d = disk(&[
            ("/r", &["a", "b", "c"]),
            ("/r/a", &[]),
            ("/r/b", &[]),
            ("/r/c", &[]),
        ]);
        let (batches, sum) = run_walk(&d, 3, &|_| Some(1));
        assert_eq!(dirs(&batches), ["/r", "/r/a", "/r/b"]);
        assert!(sum.capped && !sum.cancelled);
        assert_eq!(sum.folders, 3);
        // exactly as many folders as the cap is not "capped"
        let (_, sum) = run_walk(&d, 4, &|_| Some(1));
        assert_eq!(sum.folders, 4);
        assert!(!sum.capped);
    }

    #[test]
    fn listings_travel_in_batches_and_a_level_is_never_held_back() {
        let kids: Vec<String> = (0..40).map(|i| format!("d{i:02}")).collect();
        let kid_refs: Vec<&str> = kids.iter().map(String::as_str).collect();
        let mut spec: Vec<(&str, &[&str])> = vec![("/r", &kid_refs)];
        let paths: Vec<String> = kids.iter().map(|k| format!("/r/{k}")).collect();
        for p in &paths {
            spec.push((p.as_str(), &[]));
        }
        let (batches, sum) = run_walk(&disk(&spec), 100, &|_| Some(1));
        assert_eq!(sum.folders, 41);
        let sizes: Vec<usize> = batches.iter().map(Vec::len).collect();
        assert_eq!(sizes, [1, 16, 16, 8], "root's level, then 16s, the rest");
        assert!(sizes.iter().all(|n| *n <= WALK_BATCH));
    }

    #[test]
    fn cancelling_stops_the_walk_before_the_next_read() {
        let d = disk(&[("/r", &["a", "b"]), ("/r/a", &[]), ("/r/b", &[])]);
        let cancel = AtomicBool::new(false);
        let reads = std::cell::Cell::new(0);
        let reader = |p: &Path, _h: bool| {
            reads.set(reads.get() + 1);
            if p == Path::new("/r/a") {
                cancel.store(true, Ordering::Relaxed);
            }
            Ok(d[p].clone())
        };
        let env = WalkEnv {
            hidden: true,
            reader: &reader,
            device: &|_| Some(1),
            cancel: &cancel,
            cap: 100,
            home: Path::new("/r"),
            alias: &no_alias,
            max_listed: usize::MAX,
        };
        let mut got = Vec::new();
        let sum = walk(Path::new("/r"), &env, &mut |b| {
            got.extend(b);
            true
        });
        assert_eq!(reads.get(), 2, "/r and /r/a, not /r/b");
        assert!(sum.cancelled);
        assert!(got.len() <= 2);
        // nobody listening: it stops too
        let cancel = AtomicBool::new(false);
        let env = WalkEnv {
            cancel: &cancel,
            ..env
        };
        let mut sent = 0;
        let sum = walk(Path::new("/r"), &env, &mut |_| {
            sent += 1;
            false
        });
        assert_eq!(sent, 1);
        assert!(sum.cancelled);
    }

    #[test]
    fn the_hidden_setting_reaches_the_reader() {
        let seen = std::cell::RefCell::new(Vec::new());
        let reader = |_: &Path, h: bool| {
            seen.borrow_mut().push(h);
            Ok(vec![])
        };
        let cancel = AtomicBool::new(false);
        let env = WalkEnv {
            hidden: true,
            reader: &reader,
            device: &|_| None,
            cancel: &cancel,
            cap: 5,
            home: Path::new("/r"),
            alias: &no_alias,
            max_listed: usize::MAX,
        };
        walk(Path::new("/r"), &env, &mut |_| true);
        assert_eq!(*seen.borrow(), [true]);
    }

    /// `/` with alpha (open: a-beta, a-two), beta, gamma and a Korean name
    /// the way macOS stores it (NFD); the cursor on `/`.
    fn searchable() -> TreeView {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "월간 보고서".nfd().collect();
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(
            Path::new("/"),
            Ok(vec![
                sub("/", "alpha"),
                sub("/", "beta"),
                sub("/", "gamma"),
                sub("/", &nfd),
            ]),
        );
        t.cursor = PathBuf::from("/alpha");
        assert_eq!(t.expand(), [PathBuf::from("/alpha")]);
        t.loaded(
            Path::new("/alpha"),
            Ok(vec![
                sub("/alpha", "a-beta"),
                sub("/alpha", "a.b"),
                sub("/alpha", "axb"),
            ]),
        );
        t.home();
        t
    }

    fn type_into(t: &mut TreeView, text: &str) {
        for c in text.chars() {
            t.search_edit(|v, at| {
                v.insert(v.char_indices().nth(*at).map_or(v.len(), |(i, _)| i), c);
                *at += 1;
            });
        }
    }

    fn at(t: &TreeView) -> String {
        t.shown().to_string_lossy().replace('\\', "/")
    }

    #[test]
    fn typing_goes_to_the_first_match_at_or_after_the_start_and_wraps() {
        let mut t = searchable();
        t.cursor = PathBuf::from("/gamma");
        t.search_open();
        assert!(t.search_active());
        type_into(&mut t, "beta");
        // beta (below gamma? no: above) -> after gamma comes the Korean one,
        // so it wraps to the first match from the top
        assert_eq!(at(&t), "/alpha/a-beta");
        assert_eq!(t.search_query(), "beta");
        // a start above the matches finds the first one below it
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "beta");
        assert_eq!(at(&t), "/alpha/a-beta");
        // narrowing the text searches from the start again, not from the match
        let mut t = searchable();
        t.cursor = PathBuf::from("/beta");
        t.search_open();
        type_into(&mut t, "g");
        assert_eq!(at(&t), "/gamma");
        type_into(&mut t, "x");
        assert_eq!(at(&t), "/gamma", "no match: the cursor stays");
        assert_eq!(t.search_status(), (0, 0));
        // an empty query goes back to where the search began
        t.search_edit(|v, c| {
            v.clear();
            *c = 0;
        });
        assert_eq!(at(&t), "/beta");
    }

    #[test]
    fn the_match_ignores_case_and_composition_and_is_a_plain_substring() {
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "GAMM");
        assert_eq!(at(&t), "/gamma");
        // typed composed, stored decomposed
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "보고");
        assert!(crate::pattern::fold_text(&at(&t)).ends_with("고서"));
        // typed decomposed, stored composed (a NFC name)
        use unicode_normalization::UnicodeNormalization;
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "보고서"), sub("/", "x")]));
        t.search_open();
        let nfd: String = "보고".nfd().collect();
        type_into(&mut t, &nfd);
        assert_eq!(at(&t), "/보고서");
        // `.` is a dot, not "any character"
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "a.b");
        assert_eq!(at(&t), "/alpha/a.b");
        assert_eq!(t.search_status(), (1, 1));
    }

    #[test]
    fn next_and_previous_wrap_and_the_count_is_known() {
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "b"); // a-beta, a.b, axb, beta
        assert_eq!(at(&t), "/alpha/a-beta");
        assert_eq!(t.search_status(), (1, 4));
        t.search_step(1);
        assert_eq!((at(&t), t.search_status()), ("/alpha/a.b".into(), (2, 4)));
        t.search_step(1);
        t.search_step(1);
        assert_eq!((at(&t), t.search_status()), ("/beta".into(), (4, 4)));
        t.search_step(1);
        assert_eq!(at(&t), "/alpha/a-beta", "wraps to the first");
        t.search_step(-1);
        assert_eq!(at(&t), "/beta", "and back to the last");
        t.search_step(-1);
        assert_eq!(at(&t), "/alpha/axb");
    }

    #[test]
    fn enter_keeps_the_cursor_and_esc_goes_back_with_the_scroll() {
        let mut t = searchable();
        t.scroll = 2;
        t.search_open();
        type_into(&mut t, "gam");
        assert_eq!(at(&t), "/gamma");
        let mut kept = t.clone();
        kept.search_accept();
        assert!(!kept.search_active());
        assert_eq!(at(&kept), "/gamma");
        t.search_cancel();
        assert!(!t.search_active());
        assert_eq!(at(&t), "/");
        assert_eq!(t.scroll, 2);
        assert_eq!(t.search_query(), "");
    }

    #[test]
    fn favorites_and_recent_rows_match_by_their_text_and_keep_their_identity() {
        let mut t = searchable();
        t.set_places(
            &[(PathBuf::from("/alpha"), Some("웹 서버".into()))],
            &[PathBuf::from("/gamma")],
        );
        t.home();
        t.search_open();
        type_into(&mut t, "서버");
        let rows = t.rows();
        let cur = t.cursor_index(&rows);
        assert_eq!(
            rows[cur].kind,
            RowKind::Place,
            "the favorite, not the folder"
        );
        assert_eq!(at(&t), "/alpha");
        // the same path as a tree row is another match
        let mut t2 = t.clone();
        t2.search_cancel();
        t2.home();
        t2.search_open();
        type_into(&mut t2, "alpha");
        assert_eq!(t2.search_status().1, 2, "the favorite and the folder");
        // headings are never matches
        let mut t3 = t.clone();
        t3.search_cancel();
        t3.search_open();
        type_into(&mut t3, "F11");
        assert_eq!(t3.search_status(), (0, 0));
    }

    #[test]
    fn new_rows_update_the_matches_but_never_move_the_cursor_off_a_match() {
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "zeta");
        assert_eq!(at(&t), "/", "nothing yet");
        // a listing arrives that has one
        t.loaded(
            Path::new("/alpha"),
            Ok(vec![sub("/alpha", "a-beta"), sub("/alpha", "zeta-1")]),
        );
        t.search_refresh();
        assert_eq!(at(&t), "/alpha/zeta-1");
        // more rows above it do not take the cursor away from it
        t.search_edit(|v, c| {
            v.clear();
            *c = 0;
        });
        type_into(&mut t, "beta");
        assert_eq!(at(&t), "/alpha/a-beta");
        t.search_step(1);
        assert_eq!(at(&t), "/beta");
        t.loaded(
            Path::new("/alpha"),
            Ok(vec![sub("/alpha", "0-beta"), sub("/alpha", "a-beta")]),
        );
        t.search_refresh();
        assert_eq!(at(&t), "/beta", "still on the match it was on");
        assert_eq!(t.search_status(), (3, 3));
    }

    #[test]
    fn the_query_has_a_caret() {
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "gamma");
        t.search_edit(|_, c| *c = 2);
        type_into(&mut t, "X");
        assert_eq!(t.search_query(), "gaXmma");
        assert_eq!(t.search_caret(), 3);
    }

    #[test]
    fn the_hint_shows_the_keys_that_go_up_and_to_the_top_at_every_width() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            for preset in ["mdir", "vim"] {
                let km = crate::keymap::Keymap::preset(preset).unwrap();
                for cols in [40u16, 60, 80, 100, 120, 200] {
                    let text = crate::i18n::with_lang(lang, || hint(&km, HintMode::Idle, cols));
                    assert!(
                        UnicodeWidthStr::width(text.as_str()) + 4 <= cols as usize,
                        "{lang:?} {cols}: {text}"
                    );
                    let (up, top) = match lang {
                        crate::i18n::Lang::Ko => ("Backspace 위로", "\\ 최상위"),
                        _ => ("Backspace up", "\\ top"),
                    };
                    assert!(text.contains(up) && text.contains(top), "{cols}: {text}");
                }
                let wide = crate::i18n::with_lang(lang, || hint(&km, HintMode::Idle, 120));
                for k in ["←→", "* _", "/ ", "Enter", "Esc"] {
                    assert!(wide.contains(k), "{k}: {wide}");
                }
            }
        }
        // the configured keys, and nothing for an unbound one
        let cfg: crate::keymap::KeysConfig =
            toml::from_str("[tree]\nhome = [\"F4\"]\nparent = []\n").unwrap();
        let km = crate::keymap::build(&cfg).0;
        let text = crate::i18n::with_lang(crate::i18n::Lang::En, || hint(&km, HintMode::Idle, 120));
        assert!(text.contains("F4 top") && !text.contains(" up"), "{text}");
    }

    /// Nothing is cut off on a small screen either: the way to the top and
    /// the way out are drawn whole.
    #[test]
    fn the_hint_is_drawn_whole_on_a_narrow_screen() {
        let theme = crate::theme::builtin("mdir").unwrap();
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            for preset in ["mdir", "vim"] {
                let km = crate::keymap::Keymap::preset(preset).unwrap();
                for cols in [24u16, 30, 40, 50] {
                    let text = crate::i18n::with_lang(lang, || hint(&km, HintMode::Idle, cols));
                    assert!(
                        text.contains('\\') && text.contains("Esc"),
                        "{cols}: {text}"
                    );
                    let mut t = tree();
                    let mut term =
                        ratatui::Terminal::new(ratatui::backend::TestBackend::new(cols, 5))
                            .unwrap();
                    term.draw(|f| render(f, &mut t, &theme, &text, false, &Footer::default()))
                        .unwrap();
                    let bottom = text_rows(term.backend().buffer())[4].clone();
                    assert!(
                        bottom.contains(&format!(" {text} ")),
                        "{cols}: {bottom} / {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_hint_names_the_configured_keys_and_fits_80_columns() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            for preset in ["mdir", "vim"] {
                let km = crate::keymap::Keymap::preset(preset).unwrap();
                for mode in [
                    HintMode::Idle,
                    HintMode::Walking(10_000),
                    HintMode::Search(Scope::Opened),
                    HintMode::Search(Scope::All),
                ] {
                    let text = crate::i18n::with_lang(lang, || hint(&km, mode, 80));
                    // " {hint} " in a border of 80 columns, minus the corners
                    assert!(
                        UnicodeWidthStr::width(text.as_str()) + 2 <= 80 - 2,
                        "{lang:?} {preset} {mode:?}: {text}"
                    );
                    // and it is what the screen really shows, whole
                    let theme = crate::theme::builtin("mdir").unwrap();
                    let mut t = tree();
                    let mut term =
                        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 5)).unwrap();
                    term.draw(|f| render(f, &mut t, &theme, &text, false, &Footer::default()))
                        .unwrap();
                    let bottom = text_rows(term.backend().buffer())[4].clone();
                    assert!(bottom.contains(&text), "{bottom} / {text}");
                }
            }
        }
        let km = crate::keymap::Keymap::preset("mdir").unwrap();
        let idle = crate::i18n::with_lang(crate::i18n::Lang::En, || hint(&km, HintMode::Idle, 80));
        assert!(idle.contains("* _") && idle.contains("/ search"), "{idle}");
        // remapped keys are the ones shown; an unbound action is left out
        let cfg: crate::keymap::KeysConfig =
            toml::from_str("[tree]\nexpand_all = [\"F4\"]\nsearch = []\n").unwrap();
        let km = crate::keymap::build(&cfg).0;
        let idle = crate::i18n::with_lang(crate::i18n::Lang::En, || hint(&km, HintMode::Idle, 80));
        assert!(idle.contains("F4 _"), "{idle}");
        assert!(!idle.contains("search"), "{idle}");
        // the walking hint counts
        let walking = crate::i18n::with_lang(crate::i18n::Lang::En, || {
            hint(&km, HintMode::Walking(42), 80)
        });
        assert!(
            walking.contains("42") && walking.contains("Esc stop"),
            "{walking}"
        );
    }

    #[test]
    fn the_search_line_and_its_note_take_the_last_rows() {
        let mut t = tree();
        let theme = crate::theme::builtin("mdir").unwrap();
        let footer = Footer {
            note: Some("no match".into()),
            search: Some(SearchLine {
                query: "한글".into(),
                caret: 1,
                count: "3/12".into(),
                searching: false,
            }),
        };
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 10)).unwrap();
        term.draw(|f| render(f, &mut t, &theme, "Esc", false, &footer))
            .unwrap();
        let rows = text_rows(term.backend().buffer());
        assert_eq!(rows[7], "│no match                    │");
        assert_eq!(rows[8], "│/한글                   3/12│");
        // the cursor row stays visible with the lines in the way
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 5)).unwrap();
        t.end();
        term.draw(|f| render(f, &mut t, &theme, "Esc", false, &footer))
            .unwrap();
        // no room: the tree wins over the lines, and nothing panics
        for (w, h) in [(0, 0), (1, 1), (5, 2), (3, 3), (30, 4)] {
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
            term.draw(|f| render(f, &mut t, &theme, "Esc", false, &footer))
                .unwrap();
        }
    }

    #[test]
    fn a_walk_over_real_folders_with_odd_names_skips_hidden_ones_and_links() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        std::fs::create_dir_all(r.join("공 백/it's q")).unwrap();
        std::fs::create_dir_all(r.join("plain/inner")).unwrap();
        std::fs::create_dir_all(r.join(".hidden/x")).unwrap();
        std::fs::write(r.join("plain/file.txt"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(r, r.join("plain/loop")).unwrap();
        let cancel = AtomicBool::new(false);
        for hidden in [false, true] {
            let reader = |p: &Path, h: bool| read_subdirs(p, h);
            let env = WalkEnv {
                hidden,
                reader: &reader,
                device: &crate::search::device_of,
                cancel: &cancel,
                cap: WALK_CAP,
                home: r,
                alias: &no_alias,
                max_listed: usize::MAX,
            };
            let mut got: Vec<PathBuf> = Vec::new();
            let sum = walk(r, &env, &mut |b| {
                got.extend(b.into_iter().map(|(d, res)| {
                    assert!(res.is_ok());
                    d
                }));
                true
            });
            let rel: Vec<String> = got
                .iter()
                .map(|p| {
                    p.strip_prefix(r)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .collect();
            let mut want = vec!["", "공 백", "plain", "공 백/it's q", "plain/inner"];
            if hidden {
                want.extend([".hidden", ".hidden/x"]);
            }
            let mut have = rel.clone();
            have.sort();
            want.sort();
            assert_eq!(have, want, "hidden={hidden}");
            assert_eq!(sum.folders, want.len());
            assert!(!sum.capped && !sum.cancelled);
        }
    }

    #[test]
    fn a_walk_may_enter_the_devices_of_the_start_folder_and_its_ancestors() {
        // macOS: `/` and `/Users` are different volumes; the walk starts in
        // a folder on one of them and may meet the other
        let spec = [
            ("/Users/me/proj", &["a", "vol", "mnt"][..]),
            ("/Users/me/proj/a", &[]),
            ("/Users/me/proj/vol", &[]),
            ("/Users/me/proj/mnt", &["never"]),
            ("/Users/me/proj/mnt/never", &[]),
        ];
        let disk: HashMap<PathBuf, Vec<Sub>> = spec
            .iter()
            .map(|(d, names)| {
                (
                    PathBuf::from(d),
                    names.iter().map(|n| sub(d, n)).collect::<Vec<_>>(),
                )
            })
            .collect();
        let dev = |p: &Path| {
            Some(if p.starts_with("/Users/me/proj/mnt") {
                3
            } else if p.starts_with("/Users/me/proj/vol") || p == Path::new("/") {
                1
            } else {
                2
            })
        };
        let cancel = AtomicBool::new(false);
        let reader = |p: &Path, _h: bool| Ok(disk.get(p).cloned().unwrap_or_default());
        let env = WalkEnv {
            hidden: false,
            reader: &reader,
            device: &dev,
            cancel: &cancel,
            cap: 100,
            home: Path::new("/Users/me/proj"),
            alias: &no_alias,
            max_listed: usize::MAX,
        };
        let mut got = Vec::new();
        walk(Path::new("/Users/me/proj"), &env, &mut |b| {
            got.extend(b.into_iter().map(|(d, _)| d));
            true
        });
        let got: Vec<String> = got
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect();
        assert_eq!(
            got,
            ["/Users/me/proj", "/Users/me/proj/a", "/Users/me/proj/vol"],
            "vol is on `/`'s device, an ancestor's; mnt is on another"
        );
        // the walk's own folder counts too, though no ancestor shares it
        let dev = |p: &Path| {
            Some(if p.starts_with("/Users/me/proj") {
                5
            } else {
                1
            })
        };
        let env = WalkEnv {
            device: &dev,
            home: Path::new("/Users"),
            ..env
        };
        let mut got = Vec::new();
        walk(Path::new("/Users/me/proj"), &env, &mut |b| {
            got.extend(b.into_iter().map(|(d, _)| d));
            true
        });
        assert_eq!(got.len(), 5, "everything below, mnt included: {got:?}");
    }

    /// Folders for `find`: path -> subfolders; unknown paths read as empty.
    fn find_disk(spec: &[(&str, &[&str])]) -> HashMap<PathBuf, Vec<Sub>> {
        spec.iter()
            .map(|(d, names)| {
                let subs = names
                    .iter()
                    .map(|n| {
                        let link = n.ends_with('>');
                        sub(d, n.trim_end_matches('>')).tap_link(link)
                    })
                    .collect();
                (PathBuf::from(d), subs)
            })
            .collect()
    }

    impl Sub {
        fn tap_link(mut self, link: bool) -> Sub {
            self.link = link;
            self
        }
    }

    /// A real tree of folders (paths relative to it; a name `.x` is hidden).
    /// Not itself hidden, as a `tempdir()` is.
    fn real_tree(dirs: &[&str]) -> tempfile::TempDir {
        let t = tempfile::Builder::new().prefix("t").tempdir().unwrap();
        for d in dirs {
            std::fs::create_dir_all(t.path().join(d)).unwrap();
        }
        t
    }

    type Device = crate::pwalk::DeviceFn;

    /// Devices that keep a search inside the tree and the folders above it
    /// (it walks outward to the root: not through the rest of the disk). A
    /// folder in `apart` (relative to `root`) is another device.
    fn fence(root: &Path, apart: &[&str]) -> Device {
        let root = root.to_path_buf();
        let apart: Vec<PathBuf> = apart.iter().map(|a| root.join(a)).collect();
        Arc::new(move |p: &Path| {
            if apart.iter().any(|a| p.starts_with(a)) {
                Some(9)
            } else if p.starts_with(&root) || root.starts_with(p) {
                Some(1)
            } else {
                Some(8)
            }
        })
    }

    fn alias_none() -> crate::pwalk::AliasFn {
        Arc::new(no_alias)
    }

    struct Found {
        /// In the order they were sent.
        hits: Vec<PathBuf>,
        sum: FindSummary,
    }

    struct Query<'a> {
        home: PathBuf,
        text: &'a str,
        cap: usize,
        hidden: bool,
        threads: usize,
    }

    impl<'a> Query<'a> {
        fn new(home: &Path, text: &'a str) -> Query<'a> {
            Query {
                home: home.to_path_buf(),
                text,
                cap: 1000,
                hidden: false,
                threads: 4,
            }
        }
    }

    fn run_find(q: &Query, device: &Device, alias: crate::pwalk::AliasFn) -> Found {
        let hits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let h = Arc::clone(&hits);
        let sum = run_find_with(
            q,
            device,
            alias,
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |b: FindBatch| {
                h.lock().unwrap().extend(b.hits);
                true
            }),
        );
        let hits = hits.lock().unwrap().clone();
        Found { hits, sum }
    }

    fn run_find_with(
        q: &Query,
        device: &Device,
        alias: crate::pwalk::AliasFn,
        cancel: Arc<AtomicBool>,
        send: Arc<dyn Fn(FindBatch) -> bool + Send + Sync>,
    ) -> FindSummary {
        let env = FindEnv {
            hidden: q.hidden,
            device: Arc::clone(device),
            cancel,
            folded: crate::pattern::fold_text(q.text),
            home: q.home.clone(),
            cap: q.cap,
            alias,
            away: None,
            threads: q.threads,
            counts: Arc::default(),
        };
        find(&env, send)
    }

    /// The hits as paths below `root` with `/`, cut into the phases of the
    /// search (the order within one phase is not fixed: sorted).
    fn phases(f: &Found, root: &Path, sizes: &[usize]) -> Vec<Vec<String>> {
        let rel: Vec<String> = f
            .hits
            .iter()
            .map(|h| match h.strip_prefix(root) {
                Ok(r) if r.as_os_str().is_empty() => ".".to_string(),
                Ok(r) => r.to_string_lossy().replace('\\', "/"),
                Err(_) => h.to_string_lossy().replace('\\', "/"),
            })
            .collect();
        assert_eq!(rel.len(), sizes.iter().sum::<usize>(), "{rel:?}");
        let mut at = 0;
        sizes
            .iter()
            .map(|n| {
                let mut chunk = rel[at..at + n].to_vec();
                chunk.sort();
                at += n;
                chunk
            })
            .collect()
    }

    #[test]
    fn a_link_is_looked_at_only_when_its_name_matches() {
        use crate::pwalk::Visit;
        let shared = Arc::new(FindShared {
            folded: crate::pattern::fold_text("ZQ-F"),
            cap: 10,
            cancel: Arc::default(),
            counts: Arc::default(),
            send: Arc::new(|_| true),
            hits: Default::default(),
            pending: Default::default(),
            found: Default::default(),
            stopped: Default::default(),
        });
        let phase = FindPhase { shared, prev: None };
        assert!(phase.link_named("my-zq-f-link"));
        assert!(!phase.link_named("other-link"), "no stat of its target");
    }

    #[test]
    fn find_searches_the_start_folder_first_then_outward_without_repeating() {
        let t = real_tree(&[
            "h/p/x-zq-f",
            "h/p/y/zq-f-deep",
            "h/zq-f-sib",
            "h/q/z-zq-f",
            "zq-f-top",
            "other/zq-f-o",
        ]);
        let root = t.path();
        let dev = fence(root, &[]);
        let q = Query::new(&root.join("h/p"), "ZQ-F");
        let f = run_find(&q, &dev, alias_none());
        assert_eq!(
            phases(&f, root, &[2, 2, 2]),
            [
                vec!["h/p/x-zq-f", "h/p/y/zq-f-deep"],
                vec!["h/q/z-zq-f", "h/zq-f-sib"],
                vec!["other/zq-f-o", "zq-f-top"],
            ],
            "the start folder, its parent, then the next one up"
        );
        // every folder was read once: the three trees (4 each) and the
        // folders above, one each
        let above = root.ancestors().count() - 1;
        assert_eq!(f.sum.scanned, 12 + above, "no folder read twice");
        assert_eq!(f.sum.found, 6);
        assert!(!f.sum.capped && !f.sum.cancelled && f.sum.errors == 0);
        // the start folder and the ancestors are themselves candidates
        let q = Query::new(&root.join("h/p"), "h");
        let f = run_find(&q, &dev, alias_none());
        let rel: Vec<_> = f
            .hits
            .iter()
            .filter_map(|h| h.strip_prefix(root).ok())
            .map(|r| r.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(rel.contains(&"h".to_string()), "the parent: {rel:?}");
        let q = Query::new(&root.join("h/p"), "p");
        let f = run_find(&q, &dev, alias_none());
        assert!(
            f.hits.contains(&root.join("h/p")),
            "the start itself: {:?}",
            f.hits
        );
        // names are compared the way the opened-folders search does
        assert!(name_matches(
            "월간 보고서",
            &crate::pattern::fold_text("보고")
        ));
        assert!(!name_matches("abc", ""));
    }

    #[test]
    fn find_enters_only_the_devices_of_home_and_its_ancestors() {
        let t = real_tree(&[
            "h/p/ok/zq-f-ok",
            "h/p/zq-f-mnt/zq-f-in",
            "vol/zq-f-vol",
            "zq-f-net/zq-f-inside",
        ]);
        let root = t.path();
        let dev = fence(root, &["h/p/zq-f-mnt", "zq-f-net"]);
        let q = Query::new(&root.join("h/p"), "zq-f");
        let f = run_find(&q, &dev, alias_none());
        // the other devices' folders are named, not entered
        assert_eq!(
            phases(&f, root, &[2, 0, 2]),
            [
                vec!["h/p/ok/zq-f-ok", "h/p/zq-f-mnt"],
                vec![],
                vec!["vol/zq-f-vol", "zq-f-net"],
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn find_names_a_link_to_a_folder_but_does_not_follow_it() {
        let t = real_tree(&["h/ok/zq-f-ok", "h/plain"]);
        let root = t.path();
        std::os::unix::fs::symlink(root.join("h/ok"), root.join("h/zq-f-link")).unwrap();
        std::os::unix::fs::symlink(root.join("h/plain"), root.join("h/loop")).unwrap();
        // a link to a file is not a folder
        std::fs::write(root.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(root.join("file"), root.join("h/zq-f-file")).unwrap();
        let dev = fence(root, &[]);
        let f = run_find(&Query::new(&root.join("h"), "zq-f"), &dev, alias_none());
        assert_eq!(
            phases(&f, root, &[2]),
            [vec!["h/ok/zq-f-ok", "h/zq-f-link"]],
            "the link is named once, and what is behind it is not seen twice"
        );
    }

    #[test]
    fn find_stops_at_the_cap_and_says_so_even_when_nothing_more_was_left() {
        let t = real_tree(&["h/zq-f-1", "h/zq-f-2", "h/zq-f-3"]);
        let root = t.path();
        let dev = fence(root, &[]);
        let mut q = Query::new(&root.join("h"), "zq-f");
        q.cap = 2;
        let f = run_find(&q, &dev, alias_none());
        assert_eq!(f.hits.len(), 2);
        assert!(f.sum.capped && f.sum.found == 2 && !f.sum.cancelled);
        q.cap = 3;
        let f = run_find(&q, &dev, alias_none());
        assert!(f.sum.capped && f.sum.found == 3, "{:?}", f.sum);
        q.cap = 4;
        let f = run_find(&q, &dev, alias_none());
        assert!(!f.sum.capped && f.sum.found == 3, "{:?}", f.sum);
    }

    #[cfg(unix)]
    #[test]
    fn find_counts_unreadable_folders_and_goes_on() {
        use std::os::unix::fs::PermissionsExt;
        let t = real_tree(&["h/p/zq-f-a", "h/dead/zq-f-hidden-below", "h/zq-f-b"]);
        let root = t.path();
        let dead = root.join("h/dead");
        std::fs::set_permissions(&dead, std::fs::Permissions::from_mode(0o000)).unwrap();
        let readable = std::fs::read_dir(&dead).is_ok(); // root ignores modes
        let dev = fence(root, &[]);
        let f = run_find(&Query::new(&root.join("h"), "zq-f"), &dev, alias_none());
        std::fs::set_permissions(&dead, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert_eq!(f.sum.errors, 1, "{:?}", f.sum);
            assert_eq!(phases(&f, root, &[2]), [vec!["h/p/zq-f-a", "h/zq-f-b"]]);
        }
    }

    #[test]
    fn find_sees_cancel_partway_through_the_children_and_nobody_listening_and_an_empty_query() {
        let names: Vec<String> = (0..300).map(|i| format!("c{i:03}")).collect();
        let dirs: Vec<String> = names.iter().map(|n| format!("h/{n}")).collect();
        let refs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        let t = real_tree(&refs);
        let root = t.path();
        let home = root.join("h");
        // cancel is set while the fifth child is looked at: no more follow
        let cancel = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let fenced = fence(root, &[]);
        let (c, n, h) = (Arc::clone(&cancel), Arc::clone(&stats), home.clone());
        let device: Device = Arc::new(move |p: &Path| {
            if p.parent() == Some(h.as_path()) && n.fetch_add(1, Ordering::SeqCst) == 4 {
                c.store(true, Ordering::Relaxed);
            }
            fenced(p)
        });
        let mut q = Query::new(&home, "zzz-never");
        q.threads = 1;
        let sum = run_find_with(&q, &device, alias_none(), cancel, Arc::new(|_| true));
        assert!(sum.cancelled, "{sum:?}");
        assert_eq!(stats.load(Ordering::SeqCst), 5, "stopped between children");
        // nobody listens: the first batch with news ends it
        let t = real_tree(&["h/zq-f-1", "h/zq-f-2", "h/zq-f-3"]);
        let root = t.path();
        let dev = fence(root, &[]);
        let q = Query::new(&root.join("h"), "zq-f");
        let cancel = Arc::new(AtomicBool::new(false));
        let sum = run_find_with(
            &q,
            &dev,
            alias_none(),
            Arc::clone(&cancel),
            Arc::new(|_| false),
        );
        assert!(sum.cancelled && !sum.capped, "{sum:?}");
        // nothing to look for: nothing looked at
        let q = Query::new(&root.join("h"), "");
        let sum = run_find_with(&q, &dev, alias_none(), cancel, Arc::new(|_| true));
        assert_eq!((sum.scanned, sum.found), (0, 0));
    }

    #[test]
    fn find_sends_nothing_but_hits_and_keeps_exact_totals_in_the_shared_counts() {
        let dirs: Vec<String> = (0..70).map(|i| format!("h/d{i:02}")).collect();
        let refs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        let t = real_tree(&refs);
        let root = t.path();
        let dev = fence(root, &[]);
        let sends = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let s = Arc::clone(&sends);
        let q = Query::new(&root.join("h"), "zzz-none");
        let sum = run_find_with(
            &q,
            &dev,
            alias_none(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |_: FindBatch| {
                s.fetch_add(1, Ordering::SeqCst);
                true
            }),
        );
        assert_eq!(sends.load(Ordering::SeqCst), 0, "no progress messages");
        // h and its 70, the folder around them, and each one above that
        let above = root.ancestors().count() - 1;
        assert_eq!(sum.scanned, 70 + 1 + 1 + above);
        assert_eq!((sum.found, sum.errors), (0, 0));
    }

    #[test]
    fn find_sends_a_hit_before_the_stat_that_may_block() {
        let t = real_tree(&["h/zq-f-1"]);
        let root = t.path();
        let home = root.join("h");
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let at_stat = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let fenced = fence(root, &[]);
        let (s, a, target) = (Arc::clone(&sent), Arc::clone(&at_stat), home.join("zq-f-1"));
        let device: Device = Arc::new(move |p: &Path| {
            // the stat of the folder that matched: nothing else could have
            // sent the hit yet (one thread)
            if p == target {
                a.store(s.load(Ordering::SeqCst), Ordering::SeqCst);
            }
            fenced(p)
        });
        let mut q = Query::new(&home, "zq-f");
        q.threads = 1;
        let s = Arc::clone(&sent);
        run_find_with(
            &q,
            &device,
            alias_none(),
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |b: FindBatch| {
                s.fetch_add(b.hits.len(), Ordering::SeqCst);
                true
            }),
        );
        assert_eq!(at_stat.load(Ordering::SeqCst), 1, "hit held back");
    }

    #[test]
    fn the_start_folders_own_match_goes_out_before_it_is_read() {
        let t = real_tree(&["zq-f-home/in"]);
        let home = t.path().join("zq-f-home");
        let counts = Arc::new(FindCounts::default());
        let first = Arc::new(std::sync::Mutex::new(None));
        let (c, f) = (Arc::clone(&counts), Arc::clone(&first));
        let env = FindEnv {
            hidden: false,
            device: fence(t.path(), &[]),
            cancel: Arc::new(AtomicBool::new(false)),
            folded: crate::pattern::fold_text("zq-f"),
            home: home.clone(),
            cap: 10,
            alias: alias_none(),
            away: None,
            threads: 1,
            counts,
        };
        let send: FindSend = Arc::new(move |b: FindBatch| {
            let read = c.scanned.load(Ordering::SeqCst);
            f.lock().unwrap().get_or_insert((b.hits, read));
            true
        });
        find(&env, send);
        // reading the folder may block: nothing was read yet
        assert_eq!(*first.lock().unwrap(), Some((vec![home], 0)));
    }

    #[test]
    fn find_skips_hidden_folders_unless_asked_and_ignore_files_hide_nothing() {
        let t = real_tree(&["h/.zq-f-hid/zq-f-in", "h/zq-f-vis/zq-f-ign", "h/zq-f-ign"]);
        let root = t.path();
        std::fs::write(
            root.join("h/.gitignore"),
            "zq-f-ign
",
        )
        .unwrap();
        std::fs::write(
            root.join("h/.ignore"),
            "zq-f-vis
",
        )
        .unwrap();
        let dev = fence(root, &[]);
        let mut q = Query::new(&root.join("h"), "zq-f");
        let f = run_find(&q, &dev, alias_none());
        assert_eq!(
            phases(&f, root, &[3]),
            [vec!["h/zq-f-ign", "h/zq-f-vis", "h/zq-f-vis/zq-f-ign"]],
            "ignore files hide nothing, hidden folders are not entered"
        );
        q.hidden = true;
        let f = run_find(&q, &dev, alias_none());
        assert_eq!(f.sum.found, 5, "{:?}", f.hits);
    }

    #[test]
    fn a_panic_in_a_thread_comes_out_of_find() {
        let dirs: Vec<String> = (0..60).map(|i| format!("h/d{i:02}/zq-f")).collect();
        let refs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        let t = real_tree(&refs);
        let root = t.path();
        let fenced = fence(root, &[]);
        let broken = root.join("h/d17");
        let device: Device = Arc::new(move |p: &Path| {
            if p == broken {
                panic!("the stat broke");
            }
            fenced(p)
        });
        let q = Query::new(&root.join("h"), "zq-f");
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_find(&q, &device, alias_none())
        }));
        assert!(got.is_err(), "the panic is not swallowed");
    }

    /// `/`, alpha (open: a-beta, a-two), beta, gamma; reads listed.
    #[test]
    fn the_scope_toggles_and_lasts_for_the_view() {
        let mut t = searchable();
        assert_eq!(t.search_scope(), Scope::Opened);
        t.search_open();
        t.search_toggle_scope();
        assert_eq!(t.search_scope(), Scope::All);
        t.search_accept();
        t.search_open();
        assert_eq!(t.search_scope(), Scope::All, "kept for the next search");
        t.search_toggle_scope();
        assert_eq!(t.search_scope(), Scope::Opened);
    }

    #[test]
    fn a_whole_disk_match_opens_its_ancestors_and_takes_the_cursor_once() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "a"), sub("/", "b")]));
        t.search_open();
        t.search_toggle_scope();
        type_into(&mut t, "deep");
        assert_eq!(at(&t), "/", "nothing found yet: the cursor stays");
        t.search_found_push(vec![PathBuf::from("/a/x/deep1")]);
        assert_eq!(t.search_status(), (1, 1));
        assert_eq!(t.cursor(), Path::new("/a/x/deep1"));
        for dir in ["/a", "/a/x"] {
            assert!(t.is_expanded(Path::new(dir)), "{dir}");
        }
        assert!(!t.is_expanded(Path::new("/a/x/deep1")));
        let mut reads = t.take_reads();
        reads.sort();
        assert_eq!(reads, [PathBuf::from("/a"), PathBuf::from("/a/x")]);
        assert!(t.take_reads().is_empty(), "handed over once");
        // until the listings arrive the cursor shows on the nearest folder
        assert_eq!(t.shown(), Path::new("/a"));
        t.loaded(Path::new("/a"), Ok(vec![sub("/a", "x")]));
        t.loaded(Path::new("/a/x"), Ok(vec![sub("/a/x", "deep1")]));
        assert_eq!(t.shown(), Path::new("/a/x/deep1"));
        // more results do not take the cursor from the current one
        t.search_found_push(vec![PathBuf::from("/b/deep2"), PathBuf::from("/b/deep3")]);
        assert_eq!(t.cursor(), Path::new("/a/x/deep1"));
        assert_eq!(t.search_status(), (1, 3));
        t.search_step(1);
        assert_eq!(t.cursor(), Path::new("/b/deep2"));
        t.search_step(-1);
        t.search_step(-1);
        assert_eq!(t.cursor(), Path::new("/b/deep3"), "wraps in found order");
        assert_eq!(t.search_status(), (3, 3));
        // a changed query forgets the results but not where the cursor is
        type_into(&mut t, "x");
        assert_eq!(t.search_status(), (0, 0));
        assert_eq!(t.cursor(), Path::new("/b/deep3"));
        t.search_found_push(vec![PathBuf::from("/b/deepx")]);
        assert_eq!(t.cursor(), Path::new("/b/deepx"), "a new first result");
    }

    #[test]
    fn esc_restores_the_expansion_from_before_the_search_and_enter_keeps_it() {
        let build = || {
            let mut t = TreeView::new(Path::new("/"));
            t.wanted();
            t.loaded(Path::new("/"), Ok(vec![sub("/", "a"), sub("/", "b")]));
            t.scroll = 1;
            t.search_open();
            t.search_toggle_scope();
            type_into(&mut t, "d");
            t.search_found_push(vec![PathBuf::from("/a/x/d")]);
            t.take_reads();
            t.loaded(Path::new("/a"), Ok(vec![sub("/a", "x")]));
            t
        };
        let mut t = build();
        assert!(t.is_expanded(Path::new("/a/x")));
        t.search_cancel();
        assert!(!t.is_expanded(Path::new("/a")) && !t.is_expanded(Path::new("/a/x")));
        assert!(t.is_expanded(Path::new("/")), "what was open stays");
        assert_eq!((at(&t), t.scroll), ("/".to_string(), 1));
        let names: Vec<String> = t.rows().iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, ["/", "a", "b"], "no x");
        let mut t = build();
        t.search_accept();
        assert!(t.is_expanded(Path::new("/a/x")));
        assert_eq!(t.cursor(), Path::new("/a/x/d"));
    }

    #[test]
    fn switching_back_to_the_opened_folders_searches_the_rows_again() {
        let mut t = searchable();
        t.search_open();
        t.search_toggle_scope();
        type_into(&mut t, "gam");
        t.search_found_push(vec![PathBuf::from("/elsewhere/gamut")]);
        assert_eq!(t.cursor(), Path::new("/elsewhere/gamut"));
        t.search_toggle_scope();
        assert_eq!(at(&t), "/gamma", "the first row match from where it began");
        assert_eq!(t.search_status(), (1, 1));
    }

    #[test]
    fn the_search_line_shows_the_scope_the_count_and_the_walk_state() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let idle = FindProgress::default();
            let c = |scope, empty, pos, total, find| search_count(scope, empty, pos, total, find);
            assert_eq!(c(Scope::Opened, false, 3, 12, idle), "[opened] 3/12");
            assert_eq!(c(Scope::Opened, true, 0, 0, idle), "[opened]");
            assert_eq!(c(Scope::Opened, false, 0, 0, idle), "[opened] 0");
            let busy = FindProgress {
                searching: true,
                scanned: 40,
                skipped: 0,
                failed: false,
            };
            assert_eq!(
                c(Scope::All, false, 3, 12, busy),
                "[all] 3/12+ · searching 40"
            );
            let done = FindProgress {
                searching: false,
                scanned: 900,
                skipped: 2,
                failed: false,
            };
            assert_eq!(
                c(Scope::All, false, 3, 12, done),
                "[all] 3/12 · done 900 · skipped 2"
            );
            assert_eq!(c(Scope::All, true, 0, 0, busy), "[all]");
        });
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let busy = FindProgress {
                searching: true,
                scanned: 1,
                skipped: 0,
                failed: false,
            };
            assert_eq!(
                search_count(Scope::All, false, 1, 2, busy),
                "[전체] 1/2+ · 찾는 중 1"
            );
        });
    }

    // ---- review fixes ----

    fn data_disk() -> HashMap<PathBuf, Vec<Sub>> {
        find_disk(&[
            ("/", &["Users", "System"]),
            ("/Users", &["joe"]),
            ("/System", &["Volumes"]),
            ("/System/Volumes", &["Data"]),
            ("/System/Volumes/Data", &["Users"]),
            ("/System/Volumes/Data/Users", &["joe"]),
        ])
    }

    fn data_alias(p: &Path) -> bool {
        p == Path::new("/System/Volumes/Data")
    }

    #[test]
    fn the_data_volume_is_the_same_folders_so_it_is_not_entered_from_above() {
        assert!(is_data_volume_alias(Path::new("/System/Volumes/Data")));
        assert!(!is_data_volume_alias(Path::new(
            "/System/Volumes/Data/Users"
        )));
        assert!(!is_data_volume_alias(Path::new("/System")));
        assert_eq!(
            volume_alias(Path::new("/System/Volumes/Data")),
            cfg!(target_os = "macos")
        );
        let disk = data_disk();
        let reader = |p: &Path, _h: bool| Ok(disk.get(p).cloned().unwrap_or_default());
        let cancel = AtomicBool::new(false);
        let walked = |root: &str, alias: &dyn Fn(&Path) -> bool| {
            let env = WalkEnv {
                hidden: false,
                reader: &reader,
                device: &|_| Some(1),
                cancel: &cancel,
                cap: 100,
                home: Path::new(root),
                alias,
                max_listed: usize::MAX,
            };
            let mut got = Vec::new();
            walk(Path::new(root), &env, &mut |b| {
                got.extend(
                    b.into_iter()
                        .map(|(d, _)| d.to_string_lossy().replace('\\', "/")),
                );
                true
            });
            got
        };
        // from `/`, `*` does not walk the data volume a second time
        let got = walked("/", &data_alias);
        assert!(got.contains(&"/Users/joe".to_string()), "{got:?}");
        assert!(
            !got.iter().any(|p| p.starts_with("/System/Volumes/Data")),
            "{got:?}"
        );
        // a walk that starts at or inside it still works
        let got = walked("/System/Volumes/Data", &data_alias);
        assert!(
            got.contains(&"/System/Volumes/Data/Users/joe".to_string()),
            "{got:?}"
        );
        // the search outward from Users/zq-f-joe: no second copy of what it saw
        let t = real_tree(&["Users/zq-f-joe", "Data/Users/zq-f-joe"]);
        let root = t.path();
        let data = root.join("Data");
        let alias = move || -> crate::pwalk::AliasFn {
            let data = data.clone();
            Arc::new(move |p: &Path| p == data)
        };
        let dev = fence(root, &[]);
        let f = run_find(
            &Query::new(&root.join("Users/zq-f-joe"), "zq-f"),
            &dev,
            alias(),
        );
        assert_eq!(phases(&f, root, &[1]), [vec!["Users/zq-f-joe"]], "once");
        let f = run_find(
            &Query::new(&root.join("Users/zq-f-joe"), "zq-f"),
            &dev,
            alias_none(),
        );
        assert_eq!(f.hits.len(), 2, "without the rule it is found twice");
        // a search that starts inside the data volume works
        let q = Query::new(&root.join("Data/Users/zq-f-joe"), "zq-f");
        let f = run_find(&q, &dev, alias());
        assert_eq!(
            phases(&f, root, &[1, 0, 0, 1]),
            [
                vec!["Data/Users/zq-f-joe"],
                vec![],
                vec![],
                vec!["Users/zq-f-joe"]
            ]
        );
    }

    #[test]
    fn esc_undoes_only_the_folders_the_search_opened() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(
            Path::new("/"),
            Ok(vec![sub("/", "a"), sub("/", "b"), sub("/", "c")]),
        );
        t.search_open();
        t.search_toggle_scope();
        type_into(&mut t, "d");
        t.walk_begin();
        t.search_found_push(vec![PathBuf::from("/a/x/d")]); // opens /a, /a/x
        t.take_reads();
        // meanwhile an expand-all opens /c and (what the search had opened) /a
        t.walk_apply(vec![
            (PathBuf::from("/c"), Ok(vec![sub("/c", "k")])),
            (PathBuf::from("/a"), Ok(vec![sub("/a", "x")])),
        ]);
        t.search_cancel();
        assert!(
            t.is_expanded(Path::new("/c")),
            "the walk's, not the search's"
        );
        assert!(t.is_expanded(Path::new("/a")), "the walk read it since");
        assert!(
            !t.is_expanded(Path::new("/a/x")),
            "only the search had opened it"
        );
        assert!(t.is_expanded(Path::new("/")));
    }

    #[test]
    fn a_link_on_the_start_folders_own_path_opens_and_other_links_do_not() {
        let mut link = sub("/h", "link");
        link.link = true;
        let mut other = sub("/h", "other");
        other.link = true;
        let mut t = TreeView::new(Path::new("/h/link"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "h")]));
        t.loaded(Path::new("/h"), Ok(vec![link, other]));
        t.loaded(Path::new("/h/link"), Ok(vec![sub("/h/link", "foo")]));
        let names: Vec<String> = t.rows().iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, ["/", "h", "link", "foo", "other"], "link is open");
        // a hit below it lands on it, and Enter would go there
        t.search_open();
        t.search_toggle_scope();
        type_into(&mut t, "foo");
        t.search_found_push(vec![PathBuf::from("/h/link/foo")]);
        assert_eq!(t.shown(), Path::new("/h/link/foo"));
        // another link stays closed
        t.search_cancel();
        t.cursor = PathBuf::from("/h/other");
        assert!(t.expand().is_empty());
    }

    #[test]
    fn a_link_on_the_start_path_opens_closes_and_is_marked_like_a_folder() {
        let mut link = sub("/h", "link");
        link.link = true;
        let mut other = sub("/h", "other");
        other.link = true;
        let mut t = TreeView::new(Path::new("/h/link"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "h")]));
        t.loaded(Path::new("/h"), Ok(vec![link, other]));
        t.loaded(Path::new("/h/link"), Ok(vec![sub("/h/link", "foo")]));
        let text = |t: &TreeView, name: &str| {
            let rows = t.rows();
            row_text(rows.iter().find(|r| r.name == name).unwrap(), false)
        };
        assert!(
            text(&t, "link").contains("[-] link"),
            "{}",
            text(&t, "link")
        );
        assert!(text(&t, "other").contains("→"), "{}", text(&t, "other"));
        // `*` and `_` accept it, and ← closes it
        t.cursor = PathBuf::from("/h/link");
        assert_eq!(t.all_target(), Some(PathBuf::from("/h/link")));
        t.collapse();
        let names: Vec<String> = t.rows().iter().map(|r| r.name.clone()).collect();
        assert_eq!(names, ["/", "h", "link", "other"], "closed");
        assert!(
            text(&t, "link").contains("[+] link"),
            "{}",
            text(&t, "link")
        );
        assert_eq!(t.cursor(), Path::new("/h/link"));
        // another link has no target and a left key goes to its parent
        t.cursor = PathBuf::from("/h/other");
        assert_eq!(t.all_target(), None);
        t.collapse();
        assert_eq!(t.cursor(), Path::new("/h"));
    }

    #[test]
    fn arrow_keys_and_idle_ticks_do_not_scan_or_refold_names() {
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "b");
        let (scans, folds) = (t.search_scans(), t.search_folds());
        for _ in 0..20 {
            t.search_step(1);
        }
        for _ in 0..5 {
            t.search_refresh();
        }
        assert_eq!(t.search_scans(), scans, "the match list is kept");
        assert_eq!(t.search_folds(), folds);
        // rows come in: only the names not seen before are compared
        let mut subs = vec![
            sub("/alpha", "a-beta"),
            sub("/alpha", "a.b"),
            sub("/alpha", "axb"),
        ];
        subs.push(sub("/alpha", "brand-new"));
        t.loaded(Path::new("/alpha"), Ok(subs));
        t.search_refresh();
        assert_eq!(t.search_folds(), folds + 1, "one new name");
        assert_eq!(t.search_status().1, 5);
    }

    #[test]
    fn landing_builds_no_rows_when_nothing_opened_and_clearing_goes_back_to_the_start() {
        let mut t = searchable();
        t.search_open();
        t.search_toggle_scope();
        type_into(&mut t, "a");
        let _ = t.rows();
        let built = t.row_builds();
        // both are open rows already: moving the cursor changes no rows
        t.search_found_push(vec![PathBuf::from("/alpha/a-beta"), PathBuf::from("/beta")]);
        t.search_step(1);
        assert_eq!(t.cursor(), Path::new("/beta"));
        let _ = t.rows();
        assert_eq!(t.row_builds(), built, "no rebuild for a cursor move");
        // clearing the query returns the cursor to where the search began
        t.search_edit(|v, c| {
            v.clear();
            *c = 0;
        });
        assert_eq!(at(&t), "/");
    }

    #[test]
    fn the_matches_are_remade_when_the_query_changes_through_the_other_scope() {
        let mut t = searchable();
        t.search_open();
        type_into(&mut t, "beta");
        assert_eq!(at(&t), "/alpha/a-beta");
        t.search_toggle_scope(); // all folders
        t.search_edit(|v, c| {
            v.clear();
            *c = 0;
        });
        type_into(&mut t, "gamma");
        t.search_toggle_scope(); // opened folders again
        assert_eq!(at(&t), "/gamma", "the beta matches are gone");
        t.search_step(1);
        assert_eq!(at(&t), "/gamma");
    }

    #[test]
    fn a_hit_missing_from_a_loaded_parent_makes_it_read_again_once() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "a")]));
        t.loaded(Path::new("/a"), Ok(vec![sub("/a", "old")]));
        t.search_open();
        t.search_toggle_scope();
        type_into(&mut t, "new");
        t.search_found_push(vec![PathBuf::from("/a/new")]);
        assert_eq!(t.take_reads(), [PathBuf::from("/a")], "stale listing");
        t.loaded(Path::new("/a"), Ok(vec![sub("/a", "old")])); // still not there
        t.search_found_push(vec![PathBuf::from("/a/new2")]);
        t.search_step(1);
        t.search_step(-1);
        assert!(t.take_reads().is_empty(), "only once per folder");
    }

    #[test]
    fn a_hit_below_a_folder_that_is_new_makes_the_old_listing_above_it_read_again_once() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "a")]));
        t.loaded(Path::new("/a"), Ok(vec![sub("/a", "old")]));
        t.search_open();
        t.search_toggle_scope();
        type_into(&mut t, "leaf");
        // `/a/new/mid` was made after `/a` was read
        let hit = PathBuf::from("/a/new/mid/leaf");
        t.search_found_push(vec![hit.clone(), PathBuf::from("/a/new/mid/leaf2")]);
        let mut reads = t.take_reads();
        reads.sort();
        assert_eq!(reads, ["/a", "/a/new", "/a/new/mid"].map(PathBuf::from));
        let old = Path::new("/a/old");
        assert!(t.rows().iter().any(|r| r.path == old), "still shown");
        t.loaded(
            Path::new("/a"),
            Ok(vec![sub("/a", "new"), sub("/a", "old")]),
        );
        t.loaded(Path::new("/a/new"), Ok(vec![sub("/a/new", "mid")]));
        let subs = vec![sub("/a/new/mid", "leaf"), sub("/a/new/mid", "leaf2")];
        t.loaded(Path::new("/a/new/mid"), Ok(subs));
        assert!(t.rows().iter().any(|r| r.path == hit), "it can be seen");
        t.search_step(1);
        t.search_step(-1);
        assert!(t.take_reads().is_empty(), "nothing is out of date now");
    }

    #[test]
    fn a_walk_stops_once_it_has_listed_too_many_subfolders() {
        let kids: Vec<String> = (0..50).map(|i| format!("k{i:02}")).collect();
        let refs: Vec<&str> = kids.iter().map(String::as_str).collect();
        let mut spec: Vec<(&str, &[&str])> = vec![("/r", &refs)];
        let paths: Vec<String> = kids.iter().map(|k| format!("/r/{k}")).collect();
        let leaf: [&str; 3] = ["x", "y", "z"];
        for p in &paths {
            spec.push((p.as_str(), &leaf));
        }
        let d = disk(&spec);
        let cancel = AtomicBool::new(false);
        let reader = |p: &Path, _h: bool| Ok(d.get(p).cloned().unwrap_or_default());
        let env = WalkEnv {
            hidden: false,
            reader: &reader,
            device: &|_| Some(1),
            cancel: &cancel,
            cap: 10_000,
            home: Path::new("/r"),
            alias: &no_alias,
            max_listed: 80,
        };
        let mut n = 0;
        let sum = walk(Path::new("/r"), &env, &mut |b| {
            n += b.len();
            true
        });
        assert!(sum.capped, "{sum:?}");
        assert!(sum.listed_limit, "it was the listed limit: {sum:?}");
        assert!(n < 51, "stopped early: {n}");
    }

    #[test]
    fn cancel_is_seen_between_the_children_of_a_wide_folder_and_listings_go_out_before_statting() {
        let kids: Vec<String> = (0..500).map(|i| format!("k{i:03}")).collect();
        let refs: Vec<&str> = kids.iter().map(String::as_str).collect();
        let d = disk(&[("/r", &refs)]);
        let cancel = AtomicBool::new(false);
        let sent = std::cell::RefCell::new(Vec::<PathBuf>::new());
        let stats = std::cell::Cell::new(0);
        let reader = |p: &Path, _h: bool| Ok(d.get(p).cloned().unwrap_or_default());
        let device = |p: &Path| {
            if p.parent() == Some(Path::new("/r")) {
                stats.set(stats.get() + 1);
                assert!(
                    sent.borrow().contains(&PathBuf::from("/r")),
                    "the parent's listing is sent before its children are statted"
                );
                if stats.get() == 3 {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            Some(1)
        };
        let env = WalkEnv {
            hidden: false,
            reader: &reader,
            device: &device,
            cancel: &cancel,
            cap: 10_000,
            home: Path::new("/r"),
            alias: &no_alias,
            max_listed: usize::MAX,
        };
        let sum = walk(Path::new("/r"), &env, &mut |b| {
            sent.borrow_mut().extend(b.into_iter().map(|(d, _)| d));
            true
        });
        assert!(sum.cancelled);
        assert!(
            stats.get() <= 4,
            "{} children statted after cancel",
            stats.get()
        );
    }

    #[test]
    fn the_search_line_and_the_no_match_note_fit_80_columns() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                let worst = [
                    (
                        FindProgress {
                            searching: true,
                            scanned: 123_456,
                            skipped: 999,
                            failed: false,
                        },
                        1000,
                        1000,
                    ),
                    (
                        FindProgress {
                            searching: false,
                            scanned: 123_456,
                            skipped: 999,
                            failed: false,
                        },
                        1000,
                        1000,
                    ),
                    (
                        FindProgress {
                            searching: false,
                            scanned: 123_456,
                            skipped: 999,
                            failed: true,
                        },
                        1000,
                        1000,
                    ),
                ];
                for (find, pos, total) in worst {
                    let c = search_count(Scope::All, false, pos, total, find);
                    // the inside of the border is 78 columns: leave 20 for the query
                    assert!(
                        UnicodeWidthStr::width(c.as_str()) <= 78 - 1 - 20,
                        "{lang:?} {c}"
                    );
                    // and what is drawn keeps it whole
                    let mut t = tree();
                    let theme = crate::theme::builtin("mdir").unwrap();
                    let footer = Footer {
                        note: None,
                        search: Some(SearchLine {
                            query: "abc".into(),
                            caret: 3,
                            count: c.clone(),
                            searching: false,
                        }),
                    };
                    let mut term =
                        ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 8)).unwrap();
                    term.draw(|f| render(f, &mut t, &theme, "Esc", false, &footer))
                        .unwrap();
                    let row = text_rows(term.backend().buffer())[6].clone();
                    assert!(row.contains(&c), "{row} / {c}");
                    assert!(row.contains("/abc"), "{row}");
                }
                let km = crate::keymap::Keymap::preset("mdir").unwrap();
                let note = no_match_note(&km, false);
                assert!(
                    UnicodeWidthStr::width(note.as_str()) <= 78,
                    "{lang:?} {note}"
                );
                assert!(note.contains("`*`") && note.contains("Tab"), "{note}");
            });
        }
    }

    fn draw(t: &mut TreeView, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        let theme = crate::theme::builtin("mdir").unwrap();
        term.draw(|f| render(f, t, &theme, "Esc", false, &Footer::default()))
            .unwrap();
        term.backend().buffer().clone()
    }

    fn text_rows(b: &ratatui::buffer::Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < b.area.width {
                    let sym = b[(x, y)].symbol();
                    row.push_str(sym);
                    x += unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row
            })
            .collect()
    }

    #[test]
    fn tree_screen_snapshot_with_cursor_and_styles() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = tree();
        let b = crate::i18n::with_lang(crate::i18n::Lang::En, || draw(&mut t, 30, 9));
        assert_eq!(
            text_rows(&b),
            [
                "┌ Directory tree ────────────┐",
                "│[-] /                       │",
                "│├─[-] home                  │",
                "││ ├─[-] me                  │",
                "││ │ └─[+] src               │",
                "││ └─[+] 공유 폴더           │",
                "│└─[+] usr                   │",
                "│                            │",
                "└ Esc ───────────────────────┘",
            ]
        );
        assert_eq!(b[(9, 3)].bg, theme.cursor_bg, "cursor on me");
        assert_eq!(b[(9, 2)].fg, theme.dir);
        assert_eq!(b[(5, 7)].bg, theme.bg);
    }

    #[test]
    fn the_icon_marks_take_the_same_columns_on_screen() {
        let mut t = tree();
        let ascii = crate::i18n::with_lang(crate::i18n::Lang::En, || draw(&mut t, 30, 9));
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 9)).unwrap();
        term.draw(|f| render(f, &mut t, &theme, "Esc", true, &Footer::default()))
            .unwrap();
        let nerd = term.backend().buffer().clone();
        let a = text_rows(&ascii);
        let n = text_rows(&nerd);
        assert_eq!(n[2], "│├─ \u{f146}  home                  │", "{n:?}");
        assert_eq!(n[4], "││ │ └─ \u{f0fe}  src               │", "{n:?}");
        assert_eq!(
            unicode_width::UnicodeWidthStr::width(a[3].as_str()),
            unicode_width::UnicodeWidthStr::width(n[3].as_str())
        );
    }

    #[test]
    fn a_short_screen_scrolls_to_the_cursor() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = tree();
        t.end(); // usr, the last row
        let b = draw(&mut t, 30, 4);
        let rows = text_rows(&b);
        assert!(rows[2].contains("usr"), "{rows:?}");
        assert_eq!(b[(9, 2)].bg, theme.cursor_bg);
        // tiny screens never panic
        for (w, h) in [(0, 0), (1, 1), (5, 2), (3, 10)] {
            draw(&mut t, w, h);
        }
    }

    #[test]
    fn folder_cursor_highlights_only_the_label_and_keeps_row_color_on_connectors() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = tree();
        // Start folder `/home/me` (`title` color on connector+mark, cursor on `me`)
        // Row 3: "││ ├─[-] me                  │"
        // x=1..9 is "│ ├─[-] " (lead), x=9..11 is "me", x=11..29 is trailing spaces
        let b = draw(&mut t, 30, 9);
        for x in 1..9 {
            assert_eq!(
                b[(x, 3)].bg,
                theme.bg,
                "lead cell x={x} must not have cursor_bg"
            );
            assert_eq!(
                b[(x, 3)].fg,
                theme.title,
                "start folder lead x={x} must keep title color"
            );
        }
        for x in 9..11 {
            assert_eq!(b[(x, 3)].bg, theme.cursor_bg, "label cell x={x}");
            assert_eq!(b[(x, 3)].fg, theme.cursor_fg, "label cell x={x}");
        }
        for x in 11..29 {
            assert_eq!(
                b[(x, 3)].bg,
                theme.bg,
                "trailing cell x={x} must not have cursor_bg"
            );
        }

        // Plain dir `usr` (`dir` color on connector+mark, cursor on `usr`)
        t.end();
        let b = draw(&mut t, 30, 9);
        // Row 6: "│└─[+] usr                   │" -> lead x=1..7, label x=7..10, tail x=10..29
        for x in 1..7 {
            assert_eq!(b[(x, 6)].bg, theme.bg, "dir lead x={x}");
            assert_eq!(b[(x, 6)].fg, theme.dir, "dir lead x={x} keeps dir color");
        }
        for x in 7..10 {
            assert_eq!(b[(x, 6)].bg, theme.cursor_bg, "dir label x={x}");
            assert_eq!(b[(x, 6)].fg, theme.cursor_fg, "dir label x={x}");
        }
        for x in 10..29 {
            assert_eq!(b[(x, 6)].bg, theme.bg, "dir tail x={x}");
        }

        // Favorite folder keeps favorite color on connector+mark, cursor on ★+name
        let favs =
            crate::places::Hotlist::from_entries(vec![crate::places::HotEntry::dir("/usr", None)]);
        t.favorites = favs.marks();
        let b = draw(&mut t, 30, 9);
        // "│└─[+] ★usr                  │" -> lead x=1..7, label x=7..11, tail x=11..29
        for x in 1..7 {
            assert_eq!(b[(x, 6)].bg, theme.bg, "fav lead x={x}");
            assert_eq!(
                b[(x, 6)].fg,
                theme.favorite,
                "fav lead x={x} keeps favorite color"
            );
        }
        for x in 7..11 {
            assert_eq!(b[(x, 6)].bg, theme.cursor_bg, "fav label x={x}");
        }
        for x in 11..29 {
            assert_eq!(b[(x, 6)].bg, theme.bg, "fav tail x={x}");
        }

        // Symlink folder keeps symlink color on connector+mark
        let mut tl = TreeView::new(Path::new("/"));
        tl.wanted();
        tl.loaded(
            Path::new("/"),
            Ok(vec![Sub {
                name: "lnk".into(),
                path: PathBuf::from("/lnk"),
                link: true,
            }]),
        );
        tl.move_by(1); // cursor on /lnk
        let b = draw(&mut tl, 30, 6);
        // Row 2: "│└─ →  lnk                   │" -> lead x=1..7, label x=7..10, tail x=10..29
        for x in 1..7 {
            assert_eq!(b[(x, 2)].bg, theme.bg, "symlink lead x={x}");
            assert_eq!(b[(x, 2)].fg, theme.symlink, "symlink lead x={x}");
        }
        for x in 7..10 {
            assert_eq!(b[(x, 2)].bg, theme.cursor_bg, "symlink label x={x}");
        }
        for x in 10..29 {
            assert_eq!(b[(x, 2)].bg, theme.bg, "symlink tail x={x}");
        }
    }

    #[test]
    fn folder_cursor_works_with_boxes_with_search_and_keeps_place_rows_full_width() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = tree();
        t.set_places(&[(PathBuf::from("/usr"), None)], &[]);

        // 1. With boxes (wide screen): tree pane highlights label only, not full row
        let b = draw(&mut t, 90, 16);
        // Find the row with `me` in the right (tree) box
        let rows = text_rows(&b);
        let y = rows.iter().position(|r| r.contains("├─[-] me")).unwrap() as u16;
        let cur_xs: Vec<u16> = (0..90)
            .filter(|&x| b[(x, y)].bg == theme.cursor_bg)
            .collect();
        assert_eq!(
            cur_xs.len(),
            2,
            "only 'me' (2 cells) highlighted: {cur_xs:?}"
        );
        assert_eq!(b[(cur_xs[0], y)].symbol(), "m");
        assert_eq!(b[(cur_xs[1], y)].symbol(), "e");

        // 2. Narrow mode (no boxes): Place row stays full-width highlighted
        t.enter_part(Part::Favorites);
        let b_narrow = draw(&mut t, 40, 10);
        let y_place = (1..9u16)
            .find(|&y| (1..39u16).any(|x| b_narrow[(x, y)].bg == theme.cursor_bg))
            .expect("place row must be highlighted");
        assert_eq!(
            b_narrow[(38, y_place)].bg,
            theme.cursor_bg,
            "Place row in narrow mode stays full width"
        );

        // 3. With search open (split view): tree pane highlights label only, hits stay full width
        t.enter_part(Part::Tree);
        t.search_open();
        t.search_edit(|s, c| {
            s.push_str("usr");
            *c = 3;
        });
        let b_search = draw(&mut t, 100, 16);
        let srows = text_rows(&b_search);
        let y_usr = srows.iter().position(|r| r.contains("└─[+] usr")).unwrap() as u16;
        // Count highlighted cells inside the left half of the tree pane
        let left_cur: Vec<u16> = (31..65)
            .filter(|&x| b_search[(x, y_usr)].bg == theme.cursor_bg)
            .collect();
        assert_eq!(
            left_cur.len(),
            3,
            "tree pane highlights only 'usr' (3 cells) with search open: {left_cur:?}"
        );
    }

    #[test]
    fn folder_cursor_is_visible_at_width_1_deep_prefix_cut_hangul_and_blank_name() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let has_cursor = |b: &ratatui::buffer::Buffer, y: u16| {
            (0..b.area.width).any(|x| b[(x, y)].bg == theme.cursor_bg)
        };

        // 1. Width 1 (inner width 1 => total box width 3)
        let mut t = tree();
        let b1 = draw(&mut t, 3, 9);
        assert!(
            (1..8u16).any(|y| has_cursor(&b1, y)),
            "cursor must be visible at inner width 1"
        );

        // 2. Prefix wider than row (deep folder, inner width 6 => total width 8)
        let mut td = TreeView::new(Path::new("/a/b/c/d/e"));
        td.wanted();
        td.loaded(Path::new("/"), Ok(vec![sub("/", "a")]));
        td.loaded(Path::new("/a"), Ok(vec![sub("/a", "b")]));
        td.loaded(Path::new("/a/b"), Ok(vec![sub("/a/b", "c")]));
        td.loaded(Path::new("/a/b/c"), Ok(vec![sub("/a/b/c", "d")]));
        td.loaded(Path::new("/a/b/c/d"), Ok(vec![sub("/a/b/c/d", "e")]));
        td.loaded(Path::new("/a/b/c/d/e"), Ok(vec![]));
        let bd = draw(&mut td, 8, 10);
        let y_e = 6u16; // row for `e`
        assert!(
            has_cursor(&bd, y_e),
            "cursor must be visible when prefix > width"
        );
        assert_eq!(
            bd[(6, y_e)].bg,
            theme.cursor_bg,
            "last inner cell highlighted when prefix exceeds width"
        );
        assert_eq!(
            bd[(1, y_e)].bg,
            theme.bg,
            "earlier prefix cells stay unhighlighted"
        );

        // 3. Wide (Hangul) letter cut at right edge:
        // "└─[+] " is 6 cells; at inner width 7 (total 9), 1 cell remains so '한' (width 2) is cut.
        // At inner width 9 (total 11), 3 cells remain so '한' (2) fits and '글' is cut.
        let mut th = TreeView::new(Path::new("/"));
        th.wanted();
        th.loaded(Path::new("/"), Ok(vec![sub("/", "한글")]));
        th.move_by(1); // cursor on /한글
        let bh_cut = draw(&mut th, 9, 6);
        assert!(
            has_cursor(&bh_cut, 2),
            "cursor must be visible when first Hangul char is cut at edge"
        );
        let bh_one = draw(&mut th, 11, 6);
        // x=1..7 is "└─[+] ", x=7..9 is "한", x=9 is "…" (the cut label keeps its ellipsis)
        assert_eq!(bh_one[(7, 2)].bg, theme.cursor_bg);
        assert_eq!(bh_one[(9, 2)].symbol(), "…");
        assert_eq!(bh_one[(9, 2)].bg, theme.cursor_bg);

        // 4. Empty-looking name (blanks only "   ")
        let mut tb = TreeView::new(Path::new("/"));
        tb.wanted();
        tb.loaded(Path::new("/"), Ok(vec![sub("/", "   ")]));
        tb.move_by(1); // cursor on "/   "
        let bb = draw(&mut tb, 20, 6);
        // x=1..7 is "└─[+] ", x=7..10 is "   ", x=10..19 is trailing space
        assert_eq!(bb[(6, 2)].bg, theme.bg);
        for x in 7..10 {
            assert_eq!(bb[(x, 2)].bg, theme.cursor_bg, "blank name cell x={x}");
        }
        assert_eq!(bb[(10, 2)].bg, theme.bg);
    }

    #[test]
    fn cursor_keeps_row_symbols_identical_across_widths_1_to_40() {
        let theme = crate::theme::builtin("mdir").unwrap();
        let long_ascii = "very_long_directory_name_that_gets_cut_with_ellipsis";
        let emoji = "👨\u{200d}👩\u{200d}👧\u{200d}👦family";
        let flag = "🇰🇷korea";
        for name in ["usr", long_ascii, "한글폴더", emoji, flag] {
            let mut t = TreeView::new(Path::new("/"));
            t.wanted();
            t.loaded(Path::new("/"), Ok(vec![sub("/", name)]));
            for inner_w in 1..=40u16 {
                let total_w = inner_w + 2;
                // Draw with cursor on `/` (row 1), so `name` (row 2) has no cursor
                t.home();
                let without = draw(&mut t, total_w, 6);
                // Draw with cursor on `name` (row 2)
                t.move_by(1);
                let with = draw(&mut t, total_w, 6);
                let row_syms = |b: &ratatui::buffer::Buffer| -> Vec<String> {
                    (1..=inner_w)
                        .map(|x| b[(x, 2)].symbol().to_string())
                        .collect()
                };
                assert_eq!(
                    row_syms(&with),
                    row_syms(&without),
                    "symbols changed under cursor for {name:?} at inner_w={inner_w}"
                );
                assert!(
                    (1..=inner_w).any(|x| with[(x, 2)].bg == theme.cursor_bg),
                    "cursor must be visible for {name:?} at inner_w={inner_w}"
                );
            }
        }
    }

    #[test]
    fn the_cursor_falls_back_to_the_nearest_shown_ancestor() {
        let mut t = tree();
        t.home();
        t.collapse(); // closes the root
        assert_eq!(t.rows().len(), 1);
        let mut t = tree();
        t.cursor = PathBuf::from("/home/me/src/deep");
        let rows = t.rows();
        assert_eq!(rows[t.cursor_index(&rows)].path, Path::new("/home/me/src"));
    }

    #[test]
    fn collapsing_the_shown_ancestor_moves_the_cursor_onto_it() {
        // /home is still loading: the cursor (/home/me) is not a row yet
        let mut t = TreeView::new(Path::new("/home/me"));
        t.wanted();
        t.loaded(
            Path::new("/"),
            sorted(vec![sub("/", "home"), sub("/", "usr")]),
        );
        let rows = t.rows();
        assert_eq!(rows[t.cursor_index(&rows)].path, Path::new("/home"));
        assert_eq!(t.shown(), Path::new("/home"), "what Enter opens");
        t.collapse(); // closes /home, the row the cursor shows on
        assert_eq!(t.cursor(), Path::new("/home"), "Enter opens what is shown");
        // a folder whose listing failed: same
        let mut t = TreeView::new(Path::new("/locked/inner"));
        t.wanted();
        t.loaded(Path::new("/"), sorted(vec![sub("/", "locked")]));
        t.loaded(Path::new("/locked"), Err("permission denied".into()));
        t.collapse();
        assert_eq!(t.cursor(), Path::new("/locked"));
    }

    #[test]
    fn rows_are_built_once_until_the_tree_changes() {
        let mut t = tree();
        let _ = t.rows();
        let built = t.row_builds();
        for _ in 0..5 {
            t.move_by(1);
            let _ = t.rows();
            let _ = t.shown();
        }
        t.move_by(-5);
        assert_eq!(t.row_builds(), built, "moving reuses the rows");
        t.move_by(3); // from / to src
        assert_eq!(t.cursor(), Path::new("/home/me/src"));
        let wanted = t.expand();
        assert_eq!(names(&t).len(), 7, "a loading row appeared");
        t.loaded(&wanted[0], sorted(vec![sub("/home/me/src", "a")]));
        assert!(
            names(&t).contains(&"        a".to_string()),
            "{:?}",
            names(&t)
        );
        t.collapse();
        assert!(!names(&t).contains(&"        a".to_string()));
        assert!(t.row_builds() > built);
    }

    #[test]
    fn favorites_and_recent_folders_come_first_and_can_be_picked() {
        let mut t = tree();
        t.set_places(
            &[(PathBuf::from("/home/me"), None)],
            &[PathBuf::from("/usr"), PathBuf::from("/home")],
        );
        let rows = t.rows();
        let kinds: Vec<&RowKind> = rows.iter().take(7).map(|r| &r.kind).collect();
        assert!(matches!(kinds[0], RowKind::Heading(_)));
        assert!(matches!(kinds[1], RowKind::Place));
        assert!(matches!(kinds[2], RowKind::Heading(_)));
        assert!(matches!(kinds[3], RowKind::Place));
        assert!(matches!(kinds[4], RowKind::Place));
        assert!(
            matches!(kinds[5], RowKind::Heading(_)),
            "a gap before the tree"
        );
        assert_eq!(rows[6].path, Path::new("/"));
        // the cursor stays on the start folder in the tree, not the favorite
        assert_eq!(rows[t.cursor_index(&rows)].path, Path::new("/home/me"));
        assert!(matches!(
            rows[t.cursor_index(&rows)].kind,
            RowKind::Folder { .. }
        ));
        // up from the tree's top reaches the places, skipping headings
        t.home();
        t.move_by(-1);
        assert_eq!(t.shown(), Path::new("/home"));
        t.move_by(-1);
        assert_eq!(t.shown(), Path::new("/usr"));
        t.move_by(-1);
        assert_eq!(t.shown(), Path::new("/home/me"));
        t.move_by(-5);
        assert_eq!(t.shown(), Path::new("/home/me"), "the first favorite");
        // a place is not expanded or collapsed
        let before = names(&t);
        assert!(t.expand().is_empty());
        t.collapse();
        assert_eq!(names(&t), before);
        assert_eq!(t.shown(), Path::new("/home/me"));
        // and down again into the tree
        t.move_by(3);
        assert_eq!(t.shown(), Path::new("/"));
        assert!(matches!(
            t.rows()[t.cursor_index(&t.rows())].kind,
            RowKind::Folder { .. }
        ));
    }

    #[test]
    fn the_place_headings_name_the_keys_they_are_given() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let mut t = tree();
            let headings = |t: &TreeView| -> Vec<String> {
                let rows = t.rows();
                rows.iter()
                    .filter_map(|r| match &r.kind {
                        RowKind::Heading(h) if !h.is_empty() => Some(h.clone()),
                        _ => None,
                    })
                    .collect()
            };
            t.set_place_keys(Some("F13".into()), None);
            t.set_places(
                &[(PathBuf::from("/home/me"), None)],
                &[PathBuf::from("/usr")],
            );
            assert_eq!(headings(&t), ["★ Favorites (F13)", "Recent"]);
            // those already listed are named again
            t.set_place_keys(None, Some("\\ g r".into()));
            assert_eq!(headings(&t), ["★ Favorites", "Recent (\\ g r)"]);
        });
    }

    #[test]
    fn an_empty_section_is_not_shown() {
        let mut t = tree();
        t.set_places(&[], &[PathBuf::from("/usr")]);
        let rows = t.rows();
        assert!(matches!(rows[0].kind, RowKind::Heading(_)));
        assert_eq!(rows[1].path, Path::new("/usr"));
        assert!(matches!(rows[2].kind, RowKind::Heading(_)));
        assert_eq!(rows[3].path, Path::new("/"));
        t.set_places(&[], &[]);
        assert_eq!(t.rows()[0].path, Path::new("/"), "no places, no headings");
    }

    #[test]
    fn places_snapshot_styles_scroll_and_long_paths() {
        use ratatui::style::Modifier;
        let theme = crate::theme::builtin("mdir").unwrap();
        let mut t = tree();
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            t.set_places(
                &[(PathBuf::from("/home/me"), None)],
                &[PathBuf::from("/srv/projects/very-long-name/the-end")],
            )
        });
        let b = draw(&mut t, 30, 14);
        assert_eq!(
            text_rows(&b)[1..6],
            [
                "│★ Favorites (F11)           │",
                "│  /home/me                  │",
                "│Recent (F12)                │",
                "│  …ts/very-long-name/the-end│",
                "│                            │",
            ]
        );
        assert!(b[(1, 1)].modifier.contains(Modifier::BOLD), "a heading");
        assert_eq!(b[(1, 1)].fg, theme.title);
        assert_eq!(b[(3, 2)].fg, theme.dir, "a place");
        // narrow: the end of a long path is what is kept
        let b = draw(&mut t, 20, 14);
        assert_eq!(text_rows(&b)[4], "│  …ng-name/the-end│");
        // short: the cursor's row is in view, and moving up brings the places
        let b = draw(&mut t, 30, 5);
        assert!(
            text_rows(&b).iter().any(|r| r.contains("[-] me")),
            "{:?}",
            text_rows(&b)
        );
        t.home();
        t.move_by(-2);
        let b = draw(&mut t, 30, 5);
        assert!(text_rows(&b).iter().any(|r| r.contains("/home/me")));
        // a listing that arrives while on a place leaves the cursor there
        t.expand();
        t.loaded(Path::new("/usr"), sorted(vec![sub("/usr", "lib")]));
        assert_eq!(t.shown(), Path::new("/home/me"));
        // PageDown from a place goes into the tree; End to the last folder
        t.move_by(3);
        assert!(matches!(
            t.rows()[t.cursor_index(&t.rows())].kind,
            RowKind::Folder { .. }
        ));
        t.end();
        assert_eq!(t.shown(), Path::new("/usr"));
    }

    #[test]
    fn a_labeled_place_keeps_its_label_and_a_plain_one_its_path_end() {
        let mut t = tree();
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            t.set_places(
                &[
                    (PathBuf::from("/srv/web"), Some("웹 \"서버\"".into())),
                    (PathBuf::from("/srv/projects/very-long-name/the-end"), None),
                ],
                &[],
            )
        });
        let rows = t.rows();
        assert_eq!(rows[1].name, "웹 \"서버\"  /srv/web");
        assert_eq!(rows[1].path, Path::new("/srv/web"));
        let b = draw(&mut t, 20, 12);
        let r = text_rows(&b);
        assert_eq!(r[2], "│  웹 \"서버\"  /srv…│", "{r:?}");
        assert_eq!(r[3], "│  …ng-name/the-end│", "{r:?}");
    }

    // ---- HDIR-168: fuzzy search ----

    /// `/` with hdir (docs, src (lib)), other (src-old), src and a Korean
    /// name the way macOS stores it (NFD); everything open, cursor on `/`.
    fn fuzzable() -> TreeView {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "월간 보고서".nfd().collect();
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(
            Path::new("/"),
            Ok(vec![
                sub("/", "hdir"),
                sub("/", "other"),
                sub("/", "src"),
                sub("/", &nfd),
            ]),
        );
        for (dir, subs) in [
            ("/hdir", vec!["docs", "src"]),
            ("/hdir/src", vec!["lib"]),
            ("/other", vec!["src-old"]),
        ] {
            t.cursor = PathBuf::from(dir);
            assert_eq!(t.expand(), [PathBuf::from(dir)]);
            t.loaded(
                Path::new(dir),
                Ok(subs.into_iter().map(|n| sub(dir, n)).collect()),
            );
        }
        t.home();
        t
    }

    fn fuzzy_search(text: &str) -> TreeView {
        let mut t = fuzzable();
        t.search_open();
        t.search_toggle_fuzzy();
        type_into(&mut t, text);
        t
    }

    /// Every match, best first, by stepping through them.
    fn fuzzy_hits(t: &mut TreeView) -> Vec<String> {
        let (_, total) = t.search_status();
        if total == 0 {
            return Vec::new();
        }
        // from the first match: one step back from it wraps to the last, so
        // go to the first by stepping until the position is 1
        for _ in 0..total {
            if t.search_status().0 == 1 {
                break;
            }
            t.search_step(1);
        }
        let mut out = Vec::new();
        for _ in 0..total {
            out.push(at(t));
            t.search_step(1);
        }
        out
    }

    #[test]
    fn fuzzy_is_off_until_asked_and_the_choice_outlasts_a_search() {
        let mut t = fuzzable();
        assert!(!t.search_fuzzy());
        t.search_open();
        t.search_toggle_fuzzy();
        assert!(t.search_fuzzy());
        t.search_accept();
        t.search_open();
        assert!(t.search_fuzzy(), "kept for the view, like the scope");
        t.search_cancel();
        t.search_open();
        assert!(t.search_fuzzy());
        t.search_toggle_fuzzy();
        assert!(!t.search_fuzzy());
    }

    #[test]
    fn fuzzy_finds_a_folder_by_the_path_above_it_and_literal_does_not() {
        let mut t = fuzzable();
        t.search_open();
        type_into(&mut t, "hdsrc");
        assert_eq!(t.search_status(), (0, 0), "not a part of any name");
        t.search_toggle_fuzzy();
        assert_eq!(fuzzy_hits(&mut t), ["/hdir/src"], "{:?}", t.search_status());
        // two words: each anywhere in the path, the last one in the name
        // (`h` and `d` of other/src-old are anywhere too)
        let mut t = fuzzy_search("hd src");
        assert_eq!((at(&t), t.search_status()), ("/hdir/src".into(), (1, 2)));
        assert_eq!(fuzzy_hits(&mut t), ["/hdir/src", "/other/src-old"]);
    }

    #[test]
    fn fuzzy_a_folder_matches_through_its_own_name_not_through_its_parents() {
        let mut t = fuzzy_search("src");
        let mut hits = fuzzy_hits(&mut t);
        assert_eq!(hits[0], "/src", "the shortest, whole match first");
        hits.sort();
        assert_eq!(hits, ["/hdir/src", "/other/src-old", "/src"]);
        // lib is under src, and not a match of it
        assert!(!hits.iter().any(|h| h == "/hdir/src/lib"));
        // the same with the path in the query
        let mut t = fuzzy_search("hdirsrc");
        assert_eq!(fuzzy_hits(&mut t), ["/hdir/src"]);
    }

    #[test]
    fn fuzzy_anchors_and_not_words_narrow_the_match() {
        let mut t = fuzzy_search("^src");
        assert_eq!(fuzzy_hits(&mut t), ["/src"], "only what starts there");
        let mut t = fuzzy_search("^hd");
        assert_eq!(fuzzy_hits(&mut t), ["/hdir"], "not what is below it");
        let mut t = fuzzy_search("src !old");
        let mut hits = fuzzy_hits(&mut t);
        hits.sort();
        assert_eq!(hits, ["/hdir/src", "/src"]);
        let mut t = fuzzy_search("!hdir src");
        let mut hits = fuzzy_hits(&mut t);
        hits.sort();
        assert_eq!(hits, ["/other/src-old", "/src"]);
        let mut t = fuzzy_search("src$");
        let mut hits = fuzzy_hits(&mut t);
        hits.sort();
        assert_eq!(hits, ["/hdir/src", "/src"], "a suffix ends the path");
    }

    #[test]
    fn fuzzy_a_query_with_nothing_to_match_is_no_search() {
        let mut t = fuzzable();
        t.search_open();
        t.search_toggle_fuzzy();
        type_into(&mut t, "src");
        assert!(t.search_effective());
        t.search_edit(|v, c| {
            v.clear();
            *c = 0;
        });
        assert!(!t.search_effective());
        assert_eq!(at(&t), "/", "back where it began");
        for q in ["!", "!old", "^", "  "] {
            type_into(&mut t, q);
            assert!(!t.search_effective(), "{q:?}");
            assert_eq!(t.search_status(), (0, 0), "{q:?}");
            assert_eq!(at(&t), "/", "{q:?}");
            t.search_edit(|v, c| {
                v.clear();
                *c = 0;
            });
        }
        type_into(&mut t, "!old src");
        assert!(t.search_effective());
        // literal: whatever is typed is a search, for that text
        t.search_toggle_fuzzy();
        assert!(t.search_effective());
        assert_eq!(t.search_status(), (0, 0), "no name holds `!old src`");
    }

    #[test]
    fn fuzzy_korean_composed_or_decomposed_matches_the_mac_name() {
        for q in ["월간보고", "보고서", "월서"] {
            let mut t = fuzzy_search(q);
            let hits = fuzzy_hits(&mut t);
            assert_eq!(hits.len(), 1, "{q}: {hits:?}");
            assert!(crate::pattern::fold_text(&hits[0]).ends_with("월간 보고서"));
        }
        use unicode_normalization::UnicodeNormalization;
        let typed: String = "보고서".nfd().collect();
        let mut t = fuzzy_search(&typed);
        assert_eq!(fuzzy_hits(&mut t).len(), 1);
    }

    #[test]
    fn fuzzy_toggling_keeps_the_text_and_searches_again_either_way() {
        let mut t = fuzzable();
        t.search_open();
        type_into(&mut t, "src");
        assert_eq!(t.search_status().1, 3, "literal: names holding `src`");
        t.search_toggle_fuzzy();
        assert_eq!(t.search_query(), "src");
        assert_eq!((at(&t), t.search_status()), ("/src".into(), (1, 3)));
        t.search_toggle_fuzzy();
        assert_eq!(t.search_query(), "src");
        assert_eq!(t.search_status().1, 3);
        // text only fuzzy finds, and back: nothing, the cursor stays
        t.search_edit(|v, c| {
            *v = "hdsrc".into();
            *c = 5;
        });
        let here = at(&t);
        t.search_toggle_fuzzy();
        assert_eq!(at(&t), "/hdir/src");
        t.search_toggle_fuzzy();
        assert_eq!((t.search_status(), at(&t)), ((0, 0), "/hdir/src".into()));
        assert_ne!(here, "");
    }

    #[test]
    fn fuzzy_ranks_by_score_then_shorter_path_then_path_order() {
        let r = |score, len, path: &str| Rank {
            score,
            len,
            path: PathBuf::from(path),
        };
        let mut v = [
            r(10, 5, "/b"),
            r(20, 9, "/z"),
            r(10, 3, "/y"),
            r(10, 5, "/a"),
            r(30, 9, "/q"),
        ];
        v.sort();
        let order: Vec<&str> = v.iter().map(|r| r.path.to_str().unwrap()).collect();
        assert_eq!(order, ["/q", "/z", "/y", "/a", "/b"]);
        assert!(r(30, 9, "/q") < r(20, 1, "/a"), "score beats length");
    }

    #[test]
    fn fuzzy_ties_in_the_opened_rows_go_by_length_then_row_order() {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(
            Path::new("/"),
            Ok(vec![
                sub("/", "k1"),
                sub("/", "k22"),
                sub("/", "k3"),
                sub("/", "k4"),
            ]),
        );
        t.home();
        t.search_open();
        t.search_toggle_fuzzy();
        // `k` and a digit: the same score for the same shape of name
        type_into(&mut t, "k");
        let hits = fuzzy_hits(&mut t);
        assert_eq!(hits.len(), 4);
        let first_long = hits.iter().position(|h| h == "/k22").unwrap();
        assert_eq!(first_long, 3, "the longer name after the shorter ones");
        assert_eq!(hits[..3], ["/k1", "/k3", "/k4"], "equal: row order");
    }

    #[test]
    fn fuzzy_steps_follow_the_ranked_order_and_wrap_with_n_of_m() {
        let mut t = fuzzy_search("src");
        let order = fuzzy_hits(&mut t);
        assert!(t.search_fuzzy());
        assert_eq!(order.len(), 3);
        assert_eq!(order[0], "/src", "the best first, not the row order");
        assert_eq!((at(&t), t.search_status()), (order[0].clone(), (1, 3)));
        t.search_step(1);
        assert_eq!((at(&t), t.search_status()), (order[1].clone(), (2, 3)));
        t.search_step(1);
        assert_eq!((at(&t), t.search_status()), (order[2].clone(), (3, 3)));
        t.search_step(1);
        assert_eq!((at(&t), t.search_status()), (order[0].clone(), (1, 3)));
        t.search_step(-1);
        assert_eq!((at(&t), t.search_status()), (order[2].clone(), (3, 3)));
    }

    #[test]
    fn fuzzy_typing_goes_to_the_best_match_not_the_next_one_after_the_start() {
        let mut t = fuzzable();
        t.cursor = PathBuf::from("/other");
        t.search_open();
        t.search_toggle_fuzzy();
        type_into(&mut t, "src");
        assert_eq!(at(&t), "/src", "the best one, wherever the search began");
        t.search_cancel();
        assert_eq!(at(&t), "/other");
    }

    #[test]
    fn fuzzy_does_not_score_again_for_steps_idle_refreshes_or_other_rows() {
        // `h` then `src`: only fuzzy finds them (hdir/src, other/src-old)
        let mut t = fuzzy_search("hsr");
        let before = t.search_folds();
        type_into(&mut t, "c");
        assert_eq!(t.search_status().1, 2);
        let (scans, folds) = (t.search_scans(), t.search_folds());
        assert_eq!(folds - before, 8, "every folder row (not the root), once");
        for _ in 0..5 {
            t.search_step(1);
            t.search_refresh();
            t.search_status();
        }
        assert_eq!((t.search_scans(), t.search_folds()), (scans, folds));
        // rows came: one pass, and only the new names are scored
        t.cursor = PathBuf::from("/hdir/docs");
        assert_eq!(t.expand(), [PathBuf::from("/hdir/docs")]);
        t.loaded(
            Path::new("/hdir/docs"),
            Ok(vec![sub("/hdir/docs", "src-new")]),
        );
        t.search_refresh();
        t.search_refresh();
        assert_eq!(t.search_scans(), scans + 1);
        assert_eq!(t.search_folds(), folds + 1);
        assert_eq!(t.search_status().1, 3, "the new folder is a match");
    }

    #[test]
    fn fuzzy_new_rows_never_move_the_cursor_off_a_match() {
        let mut t = fuzzy_search("src");
        t.search_step(1);
        let here = at(&t);
        t.cursor = PathBuf::from("/hdir/docs");
        t.expand();
        t.loaded(Path::new("/hdir/docs"), Ok(vec![sub("/hdir/docs", "src")]));
        // the cursor is on /hdir/docs, which is no match: a refresh goes to
        // the best one; but from a match it stays
        t.cursor = PathBuf::from(&here);
        t.search_refresh();
        assert_eq!(at(&t), here);
        t.cursor = PathBuf::from("/hdir/docs");
        t.search_refresh();
        assert_eq!(at(&t), "/src", "off the matches: the best one");
    }

    // The best matches first, however the batches came (the same order as
    // the workers keep).
    fn scored(n: u32, path: &str) -> (u32, PathBuf) {
        (n, PathBuf::from(path))
    }

    fn all_scope(root: &str) -> TreeView {
        let mut t = TreeView::new(Path::new(root));
        t.wanted();
        t.search_open();
        t.search_toggle_scope();
        t.search_toggle_fuzzy();
        type_into(&mut t, "x");
        t
    }

    /// Where the cursor is (`shown` is the row, and a hit may have none yet).
    fn on(t: &TreeView) -> String {
        t.cursor().to_string_lossy().replace('\\', "/")
    }

    fn found(t: &TreeView) -> Vec<String> {
        t.search
            .as_ref()
            .unwrap()
            .found
            .iter()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn fuzzy_disk_hits_are_kept_best_first_and_the_cursor_lands_on_the_best_known() {
        let mut t = all_scope("/");
        t.search_found_push_scored(vec![
            scored(10, "/a/x1"),
            scored(50, "/a/x2"),
            scored(30, "/a/x3"),
        ]);
        assert_eq!(found(&t), ["/a/x2", "/a/x3", "/a/x1"]);
        assert_eq!(on(&t), "/", "the cursor waits for the landing");
        assert!(!t.search_landed());
        t.search_fuzzy_land();
        assert!(t.search_landed());
        assert_eq!((on(&t), t.search_status()), ("/a/x2".into(), (1, 3)));
    }

    #[test]
    fn fuzzy_disk_better_hits_reorder_the_list_but_the_cursor_stays_on_its_hit() {
        let mut t = all_scope("/");
        t.search_found_push_scored(vec![scored(50, "/a/x2"), scored(10, "/a/x1")]);
        t.search_fuzzy_land();
        t.search_found_push_scored(vec![scored(90, "/b/best"), scored(60, "/b/good")]);
        assert_eq!(found(&t), ["/b/best", "/b/good", "/a/x2", "/a/x1"]);
        assert_eq!(on(&t), "/a/x2", "it did not jump");
        assert_eq!(t.search_status(), (3, 4), "its number follows it");
        // the user steps from where it is, in the new order
        t.search_step(1);
        assert_eq!((on(&t), t.search_status()), ("/a/x1".into(), (4, 4)));
        t.search_found_push_scored(vec![scored(95, "/c/top")]);
        assert_eq!(on(&t), "/a/x1");
        assert_eq!(t.search_status(), (5, 5));
        t.search_step(-1);
        assert_eq!(on(&t), "/a/x2");
    }

    #[test]
    fn fuzzy_disk_the_first_results_are_landed_on_once_and_never_again() {
        let mut t = all_scope("/");
        assert_eq!(on(&t), "/", "nothing yet: it stays");
        t.search_found_push_scored(Vec::new());
        t.search_fuzzy_land();
        assert_eq!(on(&t), "/", "no results: nothing to land on");
        t.search_found_push_scored(vec![scored(5, "/a/low")]);
        t.search_found_push_scored(vec![scored(7, "/a/mid")]);
        assert_eq!(on(&t), "/", "gathering: the cursor has not moved");
        t.search_fuzzy_land();
        assert_eq!(on(&t), "/a/mid", "the best so far");
        t.search_found_push_scored(vec![scored(1, "/a/lowest")]);
        t.search_fuzzy_land();
        assert_eq!(on(&t), "/a/mid", "landing is once");
        t.search_found_push_scored(vec![scored(99, "/a/high")]);
        assert_eq!(on(&t), "/a/mid", "a better one did not take the cursor");
        // the user moved on to the better hit: later ones leave it there
        t.search_step(-1);
        assert_eq!(on(&t), "/a/high");
        t.search_found_push_scored(vec![scored(100, "/z/best")]);
        t.search_fuzzy_land();
        assert_eq!(on(&t), "/a/high");
        assert_eq!(t.search_status(), (2, 5));
    }

    #[test]
    fn fuzzy_disk_a_step_before_the_landing_is_the_landing() {
        let mut t = all_scope("/");
        t.search_found_push_scored(vec![scored(5, "/a/low"), scored(9, "/a/best")]);
        t.search_step(1);
        assert_eq!(on(&t), "/a/best");
        assert!(t.search_landed());
        t.search_found_push_scored(vec![scored(50, "/b/better")]);
        t.search_fuzzy_land();
        assert_eq!(on(&t), "/a/best", "the user's place stands");
    }

    #[test]
    fn fuzzy_disk_ties_go_by_shorter_path_then_path_order_whatever_the_arrival() {
        let hits = [
            scored(7, "/b/zz"),
            scored(7, "/a/zz"),
            scored(7, "/q/z"),
            scored(7, "/aa/zz"),
            scored(9, "/m/zzz"),
        ];
        let want = ["/m/zzz", "/q/z", "/a/zz", "/b/zz", "/aa/zz"];
        for split in [1, 2, 5] {
            let mut t = all_scope("/");
            for chunk in hits.chunks(split) {
                t.search_found_push_scored(chunk.to_vec());
            }
            assert_eq!(found(&t), want, "batches of {split}");
        }
        let mut t = all_scope("/");
        t.search_found_push_scored(hits.iter().rev().cloned().collect());
        assert_eq!(found(&t), want, "reversed");
    }

    #[test]
    fn fuzzy_disk_keeps_the_best_cap_and_a_cursor_pushed_out_stays_put() {
        let mut t = all_scope("/");
        // the first thousand are the worst; the cursor lands on one of them
        let low: Vec<(u32, PathBuf)> = (0..FIND_CAP)
            .map(|i| scored(1, &format!("/low/d{i:04}")))
            .collect();
        t.search_found_push_scored(low);
        t.search_fuzzy_land();
        assert_eq!(found(&t).len(), FIND_CAP);
        assert_eq!(on(&t), "/low/d0000");
        let high: Vec<(u32, PathBuf)> = (0..500)
            .map(|i| scored(100, &format!("/high/d{i:04}")))
            .collect();
        t.search_found_push_scored(high);
        let f = found(&t);
        assert_eq!(f.len(), FIND_CAP, "bounded");
        assert!(f[..500].iter().all(|p| p.starts_with("/high/")));
        assert!(f[500..].iter().all(|p| p.starts_with("/low/")));
        assert_eq!(f.last().unwrap(), "/low/d0499", "the worst of them went");
        // the cursor's hit is still the first low one, which stayed in
        assert_eq!(on(&t), "/low/d0000");
        assert_eq!(t.search_status(), (501, FIND_CAP));
        // push the cursor's hit out: the cursor does not move, and does not
        // land again on the next batch
        let top: Vec<(u32, PathBuf)> = (0..600)
            .map(|i| scored(200, &format!("/top/d{i:04}")))
            .collect();
        t.search_found_push_scored(top);
        assert_eq!(found(&t).len(), FIND_CAP);
        assert_eq!(on(&t), "/low/d0000", "it did not jump");
        assert_eq!(t.search_status(), (0, FIND_CAP), "on none of the list");
        t.search_found_push_scored(vec![scored(300, "/new/best")]);
        assert_eq!(on(&t), "/low/d0000");
        // a step from outside the list starts at an end
        t.search_step(1);
        assert_eq!(on(&t), "/new/best");
    }

    #[test]
    fn fuzzy_disk_a_new_query_or_mode_forgets_the_old_hits_and_lands_again() {
        let mut t = all_scope("/");
        t.search_found_push_scored(vec![scored(5, "/a/x1")]);
        t.search_fuzzy_land();
        t.search_edit(|v, c| {
            v.push('y');
            *c += 1;
        });
        assert!(found(&t).is_empty());
        t.search_found_push_scored(vec![scored(3, "/b/xy")]);
        t.search_fuzzy_land();
        assert_eq!(on(&t), "/b/xy", "landed again for the new query");
        t.search_toggle_fuzzy();
        assert!(found(&t).is_empty());
        // scored hits are for a fuzzy search only
        t.search_found_push_scored(vec![scored(3, "/c/xy")]);
        assert!(found(&t).is_empty());
    }

    #[test]
    fn fuzzy_disk_the_list_keeps_as_many_as_the_walk_does() {
        let mut t = all_scope("/");
        t.search_found_push_capped(
            vec![scored(1, "/a/x1"), scored(3, "/a/x3"), scored(2, "/a/x2")],
            2,
        );
        t.search_found_push_capped(vec![scored(5, "/a/x5"), scored(4, "/a/x4")], 2);
        assert_eq!(found(&t), ["/a/x5", "/a/x4"]);
    }

    #[test]
    fn fuzzy_turning_it_on_for_a_query_with_no_word_goes_back_to_where_it_began() {
        for all in [false, true] {
            let mut t = fuzzable();
            t.search_open();
            if all {
                t.search_toggle_scope();
            }
            type_into(&mut t, "!src");
            if !all {
                // literal found nothing for `!src`: the cursor stayed; move it
                t.search_edit(|v, c| {
                    *v = "src".into();
                    *c = 3;
                });
                assert_eq!(at(&t), "/hdir/src", "the first one from the start");
                t.search_edit(|v, c| {
                    *v = "!src".into();
                    *c = 4;
                });
                assert_eq!(at(&t), "/hdir/src", "nothing matches: it stays");
            }
            t.search_toggle_fuzzy();
            assert!(!t.search_effective());
            assert_eq!(at(&t), "/", "back at the start (all: {all})");
        }
    }

    // ---- fuzzy: the walk ----

    struct FuzzyRun {
        hits: Vec<(u32, PathBuf)>,
        sum: FindSummary,
        counts: Arc<FindCounts>,
    }

    fn run_fuzzy(root: &Path, home: &Path, text: &str, cap: usize, threads: usize) -> FuzzyRun {
        let hits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let h = Arc::clone(&hits);
        let counts = Arc::new(FindCounts::default());
        let env = FindEnv {
            hidden: false,
            device: fence(root, &[]),
            cancel: Arc::new(AtomicBool::new(false)),
            folded: String::new(),
            home: home.to_path_buf(),
            cap,
            alias: alias_none(),
            away: None,
            threads,
            counts: Arc::clone(&counts),
        };
        let spec = FuzzySpec {
            query: crate::fuzzy::Query::parse(text),
            root: root.to_path_buf(),
            gather: GATHER_PERIOD,
        };
        let sum = find_fuzzy(
            &env,
            &spec,
            Arc::new(move |b: FindBatch| {
                assert_eq!(b.hits.len(), b.scores.len(), "a score for each hit");
                h.lock().unwrap().extend(b.scores.into_iter().zip(b.hits));
                Delivery::Sent
            }),
        );
        let hits = hits.lock().unwrap().clone();
        FuzzyRun { hits, sum, counts }
    }

    fn rel_names(root: &Path, hits: &[(u32, PathBuf)]) -> Vec<String> {
        hits.iter()
            .map(|(_, p)| {
                p.strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect()
    }

    #[test]
    fn fuzzy_find_matches_the_path_and_never_a_folder_only_through_its_parents() {
        let t = real_tree(&["h/zq-a/deep", "h/zq-b", "h/other/zq-c", "h/plain"]);
        let root = t.path();
        let r = run_fuzzy(root, &root.join("h"), "zq", 1000, 4);
        let mut names = rel_names(root, &r.hits);
        names.sort();
        assert_eq!(names, ["h/other/zq-c", "h/zq-a", "h/zq-b"]);
        assert_eq!(
            (r.sum.found, r.sum.capped, r.sum.cancelled),
            (3, false, false)
        );
        // across the separator, and the parent's own match does not carry
        let r = run_fuzzy(root, &root.join("h"), "hzqa", 1000, 4);
        assert_eq!(rel_names(root, &r.hits), ["h/zq-a"]);
        let r = run_fuzzy(root, &root.join("h"), "^h zq", 1000, 4);
        let mut names = rel_names(root, &r.hits);
        names.sort();
        assert_eq!(names, ["h/other/zq-c", "h/zq-a", "h/zq-b"]);
    }

    #[test]
    fn fuzzy_find_scores_like_the_tree_does_and_sends_them_with_the_hits() {
        let t = real_tree(&["h/zq-a", "h/zqa", "h/z-q-a"]);
        let root = t.path();
        let r = run_fuzzy(root, &root.join("h"), "zqa", 1000, 2);
        assert_eq!(r.hits.len(), 3);
        let q = crate::fuzzy::Query::parse("zqa");
        for (score, p) in &r.hits {
            let rel = p
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let (head, tail) = rel
                .rsplit_once('/')
                .map_or(("", rel.as_str()), |(h, t)| (h, t));
            let head = if head.is_empty() {
                String::new()
            } else {
                format!("{head}/")
            };
            let again = crate::fuzzy::Scorer::new().score_tail_ranked(&q, &head, tail);
            assert_eq!(Some(*score), again, "{rel}");
        }
        let best = r.hits.iter().max_by_key(|(s, _)| *s).unwrap();
        assert!(best.1.ends_with("zqa"), "{best:?}");
    }

    #[test]
    fn fuzzy_find_keeps_the_best_cap_not_the_first_and_never_stops_early() {
        // twenty weak matches and three strong ones, the weak ones first
        // in the path order
        let mut dirs: Vec<String> = (0..20).map(|i| format!("h/a{i:02}/z-x-m")).collect();
        dirs.extend(["h/zz1/zxm", "h/zz2/zxm", "h/zz3/zxm"].map(String::from));
        let refs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        let t = real_tree(&refs);
        let root = t.path();
        let home = root.join("h");
        let mut kept: Option<Vec<String>> = None;
        for threads in [1, 2, 4] {
            let r = run_fuzzy(root, &home, "zxm", 5, threads);
            assert_eq!(r.sum.found, 23, "every match is counted, {threads} threads");
            assert!(r.sum.capped && !r.sum.cancelled);
            assert_eq!(r.counts.matched.load(Ordering::SeqCst), 23);
            // the 46 folders below h, h, the root around it, and each one above
            let above = root.ancestors().count() - 1;
            assert_eq!(r.sum.scanned, 46 + 1 + 1 + above, "walked it all");
            let mut sent = r.hits.clone();
            sent.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            sent.truncate(5);
            let names = rel_names(root, &sent);
            for strong in ["h/zz1/zxm", "h/zz2/zxm", "h/zz3/zxm"] {
                assert!(names.iter().any(|n| n == strong), "{strong} in {names:?}");
            }
            match &kept {
                None => kept = Some(names),
                Some(first) => assert_eq!(first, &names, "same best five, {threads} threads"),
            }
        }
    }

    #[test]
    fn fuzzy_find_with_no_word_to_match_looks_at_nothing() {
        let t = real_tree(&["h/zq-a"]);
        let root = t.path();
        for q in ["", "!zq", "^", "   "] {
            let r = run_fuzzy(root, &root.join("h"), q, 10, 2);
            assert_eq!((r.sum.scanned, r.sum.found), (0, 0), "{q:?}");
            assert!(r.hits.is_empty());
        }
    }

    #[test]
    fn fuzzy_find_a_cancelled_walk_says_so_and_sends_no_more() {
        let t = real_tree(&["h/zq-a"]);
        let root = t.path();
        let cancel = Arc::new(AtomicBool::new(true));
        let env = FindEnv {
            hidden: false,
            device: fence(root, &[]),
            cancel,
            folded: String::new(),
            home: root.join("h"),
            cap: 10,
            alias: alias_none(),
            away: None,
            threads: 2,
            counts: Arc::default(),
        };
        let spec = FuzzySpec {
            query: crate::fuzzy::Query::parse("zq"),
            root: root.to_path_buf(),
            gather: GATHER_PERIOD,
        };
        let sum = find_fuzzy(&env, &spec, Arc::new(|_: FindBatch| Delivery::Sent));
        assert!(sum.cancelled && !sum.capped, "{sum:?}");
    }

    /// A receiver that can be closed (answers `Full`) and counts what it takes.
    struct Receiver {
        open: Arc<AtomicBool>,
        batches: Arc<std::sync::atomic::AtomicUsize>,
        full_answers: Arc<std::sync::atomic::AtomicUsize>,
        hits: Arc<std::sync::Mutex<Vec<(u32, PathBuf)>>>,
    }

    impl Receiver {
        fn new(open: bool) -> Receiver {
            Receiver {
                open: Arc::new(AtomicBool::new(open)),
                batches: Arc::default(),
                full_answers: Arc::default(),
                hits: Arc::default(),
            }
        }

        fn send(&self) -> FuzzySend {
            let (open, batches, full, hits) = (
                Arc::clone(&self.open),
                Arc::clone(&self.batches),
                Arc::clone(&self.full_answers),
                Arc::clone(&self.hits),
            );
            Arc::new(move |b: FindBatch| {
                if !open.load(Ordering::SeqCst) {
                    full.fetch_add(1, Ordering::SeqCst);
                    return Delivery::Full(b);
                }
                batches.fetch_add(1, Ordering::SeqCst);
                hits.lock()
                    .unwrap()
                    .extend(b.scores.into_iter().zip(b.hits));
                Delivery::Sent
            })
        }
    }

    fn fuzzy_env(root: &Path, home: &Path, cap: usize) -> (FindEnv, Arc<FindCounts>) {
        let counts = Arc::new(FindCounts::default());
        let env = FindEnv {
            hidden: false,
            device: fence(root, &[]),
            cancel: Arc::new(AtomicBool::new(false)),
            folded: String::new(),
            home: home.to_path_buf(),
            cap,
            alias: alias_none(),
            away: None,
            threads: 4,
            counts: Arc::clone(&counts),
        };
        (env, counts)
    }

    fn many_matches(n: usize) -> tempfile::TempDir {
        let dirs: Vec<String> = (0..n).map(|i| format!("h/zq-m{i:03}")).collect();
        let refs: Vec<&str> = dirs.iter().map(String::as_str).collect();
        real_tree(&refs)
    }

    fn fuzzy_spec(root: &Path, text: &str) -> FuzzySpec {
        FuzzySpec {
            query: crate::fuzzy::Query::parse(text),
            root: root.to_path_buf(),
            gather: GATHER_PERIOD,
        }
    }

    /// Wait for `ok`, for at most 30 s (a failure, not a hang).
    fn until(what: &str, ok: impl Fn() -> bool) {
        let start = std::time::Instant::now();
        while !ok() {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(30),
                "{what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn fuzzy_find_gathers_its_hits_instead_of_a_batch_per_folder() {
        let t = many_matches(300);
        let root = t.path();
        let (mut env, _) = fuzzy_env(root, &root.join("h"), 1000);
        // a slow disk: how long the walk takes must not decide the count
        let inner = Arc::clone(&env.device);
        env.device = Arc::new(move |p: &Path| {
            std::thread::sleep(std::time::Duration::from_millis(1));
            inner(p)
        });
        let rx = Receiver::new(true);
        let mut spec = fuzzy_spec(root, "zqm");
        // no period ends in this search: only the number gathered (and the
        // end) hands hits over
        spec.gather = std::time::Duration::from_secs(3600);
        let sum = find_fuzzy(&env, &spec, rx.send());
        assert_eq!(sum.found, 300);
        assert_eq!(rx.hits.lock().unwrap().len(), 300);
        let batches = rx.batches.load(Ordering::SeqCst);
        // one at GATHER_HITS, and one with the rest at the end
        assert_eq!(batches, 2, "batches for 300 hits");
    }

    #[test]
    fn fuzzy_find_never_waits_for_a_full_receiver_and_still_delivers_at_the_end() {
        let t = many_matches(300);
        let root = t.path();
        let (env, counts) = fuzzy_env(root, &root.join("h"), 1000);
        let rx = Receiver::new(false);
        let spec = fuzzy_spec(root, "zqm");
        let send = rx.send();
        let worker = std::thread::spawn(move || find_fuzzy(&env, &spec, send));
        // the h folder, its 300, the folder around them, and each one above
        let all = 300 + 1 + 1 + (root.ancestors().count() - 1);
        until("the whole walk is done without the receiver", || {
            counts.scanned.load(Ordering::SeqCst) >= all
        });
        // only now the end of the search tries to hand over what it kept
        until("the end tried the receiver", || {
            rx.full_answers.load(Ordering::SeqCst) >= 1
        });
        assert!(!worker.is_finished(), "its hits are not lost: it waits");
        assert_eq!(rx.batches.load(Ordering::SeqCst), 0);
        rx.open.store(true, Ordering::SeqCst);
        let sum = worker.join().unwrap();
        assert_eq!((sum.found, sum.cancelled), (300, false));
        assert_eq!(rx.hits.lock().unwrap().len(), 300, "all of them came");
        assert!(rx.batches.load(Ordering::SeqCst) <= 3);
    }

    #[test]
    fn fuzzy_find_does_not_send_what_the_best_cap_has_already_pushed_out() {
        let t = many_matches(60);
        let root = t.path();
        let (env, counts) = fuzzy_env(root, &root.join("h"), 5);
        let rx = Receiver::new(false);
        let (mut spec, send) = (fuzzy_spec(root, "zqm"), rx.send());
        // only the end hands over: never between a match and its eviction
        spec.gather = std::time::Duration::from_secs(3600);
        let worker = std::thread::spawn(move || find_fuzzy(&env, &spec, send));
        until("walked", || {
            counts.matched.load(Ordering::SeqCst) >= 60
                && rx.full_answers.load(Ordering::SeqCst) >= 1
        });
        rx.open.store(true, Ordering::SeqCst);
        let sum = worker.join().unwrap();
        assert_eq!((sum.found, sum.capped), (60, true));
        let mut got = rx.hits.lock().unwrap().clone();
        got.sort_by(|a, b| a.1.cmp(&b.1));
        // equal scores: the first five by path are the kept ones, and the
        // only ones sent
        let names = rel_names(root, &got);
        assert_eq!(
            names,
            [
                "h/zq-m000",
                "h/zq-m001",
                "h/zq-m002",
                "h/zq-m003",
                "h/zq-m004"
            ]
        );
    }

    #[test]
    fn fuzzy_find_cancelled_in_the_middle_stops_and_says_so() {
        let t = many_matches(100);
        let root = t.path();
        let (mut env, counts) = fuzzy_env(root, &root.join("h"), 1000);
        let (cancel, inner) = (Arc::clone(&env.cancel), Arc::clone(&env.device));
        env.device = Arc::new(move |p: &Path| {
            if p.ends_with("zq-m010") {
                cancel.store(true, Ordering::SeqCst);
            }
            inner(p)
        });
        let rx = Receiver::new(true);
        let sum = find_fuzzy(&env, &fuzzy_spec(root, "zqm"), rx.send());
        assert!(sum.cancelled && !sum.capped, "{sum:?}");
        let all = 100 + 1 + 1 + (root.ancestors().count() - 1);
        assert!(counts.scanned.load(Ordering::SeqCst) < all, "it stopped");
    }

    #[test]
    fn fuzzy_find_asks_whether_a_link_matters_by_its_path_before_any_look_at_it() {
        use crate::pwalk::Visit;
        let base = Arc::new(FindShared {
            folded: String::new(),
            cap: 10,
            cancel: Arc::default(),
            counts: Arc::default(),
            send: Arc::new(|_| true),
            hits: Default::default(),
            pending: Default::default(),
            found: Default::default(),
            stopped: Default::default(),
        });
        let shared = Arc::new(FuzzyShared::new(
            base,
            crate::fuzzy::Query::parse("hzq"),
            PathBuf::from("/r"),
            Arc::new(|_| Delivery::Sent),
        ));
        let phase = FuzzyPhase { shared, prev: None };
        // matched by the path above it and its name: worth a look
        assert!(phase.link_path(Path::new("/r/h/zq-link"), "zq-link"));
        // nothing in its path matches: left alone, never looked at
        assert!(!phase.link_path(Path::new("/r/x/nas"), "nas"));
        // the folders above do not carry a link in: its own name must take part
        assert!(!phase.link_path(Path::new("/r/h/zq/other"), "other"));
    }

    /// A tree for the ranking of folders only the split rule admits.
    fn split_tree() -> TreeView {
        let mut t = TreeView::new(Path::new("/"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "x")]));
        for (dir, subs) in [
            ("/x", vec!["mytest", "test"]),
            ("/x/test", vec!["a"]),
            ("/x/test/a", vec!["b"]),
            ("/x/test/a/b", vec!["static"]),
        ] {
            t.cursor = PathBuf::from(dir);
            assert_eq!(t.expand(), [PathBuf::from(dir)]);
            t.loaded(
                Path::new(dir),
                Ok(subs.into_iter().map(|n| sub(dir, n)).collect()),
            );
        }
        t.home();
        t
    }

    #[test]
    fn fuzzy_a_folder_only_the_split_rule_admits_ranks_below_every_direct_match() {
        let mut t = fuzzable_split("test");
        let hits = fuzzy_hits(&mut t);
        assert_eq!(
            hits,
            ["/x/test", "/x/mytest", "/x/test/a/b/static"],
            "the split-only one is last, whatever its score"
        );
    }

    fn fuzzable_split(text: &str) -> TreeView {
        let mut t = split_tree();
        t.search_open();
        t.search_toggle_fuzzy();
        type_into(&mut t, text);
        t
    }

    #[test]
    fn fuzzy_find_keeps_direct_matches_before_split_only_ones_when_it_has_to_choose() {
        let t = real_tree(&["x/test/a/b/static", "x/mytest"]);
        let root = t.path();
        let r = run_fuzzy(root, root, "test", 2, 2);
        let mut names = rel_names(root, &r.hits);
        names.sort();
        assert_eq!(names, ["x/mytest", "x/test"]);
        assert_eq!(r.sum.found, 3, "the split-only one still counts as a match");
        let r = run_fuzzy(root, root, "test", 3, 2);
        assert_eq!(r.hits.len(), 3);
        let best_split = r
            .hits
            .iter()
            .find(|(_, p)| p.ends_with("static"))
            .unwrap()
            .0;
        assert!(
            r.hits
                .iter()
                .filter(|(_, p)| !p.ends_with("static"))
                .all(|(s, _)| *s > best_split)
        );
    }

    #[test]
    fn fuzzy_find_delivers_every_hit_before_it_returns_even_when_the_gatherer_is_mid_send() {
        for full in [false, true] {
            let t = many_matches(100);
            let root = t.path();
            let (mut env, _) = fuzzy_env(root, &root.join("h"), 1000);
            let inside = Arc::new(AtomicBool::new(false));
            let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
            // the walk waits at one folder until the gatherer is in its send
            let (inner, ins) = (Arc::clone(&env.device), Arc::clone(&inside));
            env.device = Arc::new(move |p: &Path| {
                if p.ends_with("zq-m050") {
                    until("the gatherer sent", || ins.load(Ordering::SeqCst));
                }
                inner(p)
            });
            let (ins, ev) = (Arc::clone(&inside), Arc::clone(&events));
            let first = Arc::new(AtomicBool::new(true));
            let send: FuzzySend = Arc::new(move |b: FindBatch| {
                let gatherer = std::thread::current().name() == Some("hdir-tree-gather");
                if gatherer && first.swap(false, Ordering::SeqCst) {
                    ins.store(true, Ordering::SeqCst);
                    // the search is over, or 300 ms (it must not be)
                    let start = std::time::Instant::now();
                    while !ev.lock().unwrap().iter().any(|e| e == "done")
                        && start.elapsed() < std::time::Duration::from_millis(300)
                    {
                        std::thread::yield_now();
                    }
                    if full {
                        return Delivery::Full(b);
                    }
                }
                ev.lock().unwrap().push(format!("batch {}", b.hits.len()));
                Delivery::Sent
            });
            let mut spec = fuzzy_spec(root, "zqm");
            spec.gather = std::time::Duration::from_millis(1);
            let ev = Arc::clone(&events);
            let sum = std::thread::spawn(move || {
                let sum = find_fuzzy(&env, &spec, send);
                ev.lock().unwrap().push("done".to_string());
                sum
            })
            .join()
            .unwrap();
            assert_eq!(sum.found, 100);
            let events = events.lock().unwrap().clone();
            assert_eq!(
                events.last().map(String::as_str),
                Some("done"),
                "{events:?}"
            );
            let got: usize = events
                .iter()
                .filter_map(|e| e.strip_prefix("batch "))
                .map(|n| n.parse::<usize>().unwrap())
                .sum();
            assert_eq!(got, 100, "full={full}: {events:?}");
        }
    }

    // ---- fuzzy: the search line and the hint ----

    #[test]
    fn fuzzy_the_search_line_names_the_mode_and_fits_80_columns() {
        use unicode_width::UnicodeWidthStr;
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let idle = FindProgress::default();
            let c = |scope, fuzzy, total| search_count_mode(scope, fuzzy, false, 3, total, idle);
            assert_eq!(c(Scope::Opened, true, 12), "[opened·fuzzy] 3/12");
            assert_eq!(
                c(Scope::Opened, false, 12),
                "[opened] 3/12",
                "literal as was"
            );
            let busy = FindProgress {
                searching: true,
                scanned: 40,
                skipped: 0,
                failed: false,
            };
            assert_eq!(
                search_count_mode(Scope::All, true, false, 3, 12, busy),
                "[all·fuzzy] 3/12+ · searching 40"
            );
            assert_eq!(
                search_count_mode(Scope::All, true, true, 0, 0, busy),
                "[all·fuzzy]"
            );
        });
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let idle = FindProgress::default();
            assert_eq!(
                search_count_mode(Scope::Opened, true, false, 1, 2, idle),
                "[열린 폴더·퍼지] 1/2"
            );
            assert_eq!(
                search_count_mode(Scope::All, true, false, 1, 2, idle),
                "[전체·퍼지] 1/2 · 완료 0"
            );
        });
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            crate::i18n::with_lang(lang, || {
                let worst = FindProgress {
                    searching: false,
                    scanned: 123_456,
                    skipped: 999,
                    failed: true,
                };
                let c = search_count_mode(Scope::All, true, false, 1000, 1000, worst);
                assert!(UnicodeWidthStr::width(c.as_str()) <= 78 - 1 - 20, "{c}");
            });
        }
    }

    #[test]
    fn fuzzy_the_hint_names_the_key_in_both_modes_and_fits_80_columns() {
        use unicode_width::UnicodeWidthStr;
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            for preset in ["mdir", "vim"] {
                let km = crate::keymap::Keymap::preset(preset).unwrap();
                for mode in [
                    HintMode::Search(Scope::Opened),
                    HintMode::Search(Scope::All),
                    HintMode::Fuzzy(Scope::Opened),
                    HintMode::Fuzzy(Scope::All),
                ] {
                    let text = crate::i18n::with_lang(lang, || hint(&km, mode, 80));
                    assert!(text.contains("⇧Tab"), "{lang:?} {mode:?}: {text}");
                    assert!(
                        UnicodeWidthStr::width(text.as_str()) + 2 <= 80 - 2,
                        "{lang:?} {preset} {mode:?}: {text}"
                    );
                }
                let on =
                    crate::i18n::with_lang(lang, || hint(&km, HintMode::Fuzzy(Scope::All), 80));
                let off =
                    crate::i18n::with_lang(lang, || hint(&km, HintMode::Search(Scope::All), 80));
                assert_ne!(on, off, "the hint says which way the key turns it");
            }
        }
    }

    #[test]
    fn fuzzy_the_limit_note_says_how_many_matched_and_how_many_show() {
        use unicode_width::UnicodeWidthStr;
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            let n = fuzzy_cap_note(1000, 4321);
            assert!(
                n.contains("1000") && n.contains("4321") && n.contains("best"),
                "{n}"
            );
        });
        crate::i18n::with_lang(crate::i18n::Lang::Ko, || {
            let n = fuzzy_cap_note(1000, 4321);
            assert!(
                n.contains("1000") && n.contains("4321") && n.contains("상위"),
                "{n}"
            );
        });
        for lang in [crate::i18n::Lang::Ko, crate::i18n::Lang::En] {
            let n = crate::i18n::with_lang(lang, || fuzzy_cap_note(1000, 99_999_999));
            assert!(UnicodeWidthStr::width(n.as_str()) <= 78, "{n}");
        }
    }

    #[test]
    fn alias202_subfolders_are_read_each_from_its_own_folder() {
        let d = crate::testutil::AliasDir::look_alikes();
        let subs = read_subdirs(d.root(), true).unwrap();
        for (name, inner) in [("foo", "in_foo"), ("foo.", "in_dot"), ("foo ", "in_space")] {
            let s = subs.iter().find(|s| s.name == name).unwrap();
            let kids: Vec<String> = std::fs::read_dir(&s.path)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(kids, [inner], "{name:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn alias202_left_on_a_closed_dot_folder_goes_to_the_folder_it_is_in() {
        let d = crate::testutil::AliasDir::look_alikes();
        let dot = d.at("foo.");
        let mut t = TreeView::new(&dot);
        // every folder on the way is read as the panels would
        for dir in t.wanted() {
            let r = read_subdirs(&dir, true);
            t.loaded(&dir, r);
        }
        let home = crate::platform::exact(&d.at(""));
        let subs: Vec<String> = t
            .rows()
            .iter()
            .filter(|r| crate::platform::parent_exact(&r.path).as_deref() == Some(home.as_path()))
            .map(|r| r.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert!(subs.contains(&"foo.".to_string()), "{subs:?}");
        assert_eq!(t.cursor(), dot.as_path());
        t.collapse(); // the start folder is open: closes
        assert_eq!(t.cursor(), dot.as_path());
        t.collapse(); // closed folder: to its parent
        assert_eq!(t.cursor(), home.as_path());
    }

    /// The tree of `start`, every folder on the way read as the panels do.
    fn read_all(start: &Path, hidden: bool) -> TreeView {
        let mut t = TreeView::new(start);
        for dir in t.wanted() {
            let r = read_subdirs(&dir, hidden);
            t.loaded(&dir, r);
        }
        t
    }

    #[test]
    fn alias202_a_hidden_start_folder_with_a_dot_name_is_still_added() {
        let d = crate::testutil::AliasDir::new();
        d.dir(".foo.");
        d.dir("shown");
        let start = d.at(".foo.");
        let t = read_all(&start, false);
        let names: Vec<String> = t
            .rows()
            .iter()
            .filter_map(|r| r.path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        assert!(names.contains(&".foo.".to_string()), "{names:?}");
        assert_eq!(t.cursor(), crate::platform::exact(&start).as_path());
    }

    #[cfg(windows)]
    #[test]
    fn alias202_a_closed_dot_folder_stays_closed_after_collapse_all_and_reload() {
        let d = crate::testutil::AliasDir::look_alikes();
        let home = d.root().to_path_buf();
        let dot = d.at("foo.");
        let mut t = read_all(&home, true);
        // open `foo.` (the cursor goes to its row first)
        while t.cursor() != dot.as_path() {
            let before = t.cursor().to_path_buf();
            t.move_by(1);
            assert_ne!(t.cursor(), before, "foo. is a row");
        }
        for dir in t.expand() {
            let r = read_subdirs(&dir, true);
            t.loaded(&dir, r);
        }
        assert!(t.is_expanded(&dot));
        // collapse everything below the folder it is in
        while t.cursor() != home.as_path() {
            t.move_by(-1);
        }
        assert_eq!(t.collapse_all().as_deref(), Some(home.as_path()));
        assert!(!t.is_expanded(&dot), "closed with the rest");
        assert!(!t.children.contains_key(&dot), "and forgotten");
        // read again: the dot folder is a closed row, not opened by itself
        let r = read_subdirs(&home, true);
        t.loaded(&home, r);
        assert!(!t.is_expanded(&dot));
    }
}

/// The list of matches beside the tree, and Backspace to the parent.
#[cfg(test)]
mod fav_mark_tests {
    use super::*;
    use crate::places::{HotEntry, Hotlist};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    fn theme() -> crate::theme::Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    fn sub(parent: &str, name: &str) -> Sub {
        Sub {
            name: name.into(),
            path: Path::new(parent).join(name),
            link: false,
        }
    }

    /// `/r` holding `fav` and `plain`, the cursor on `/r`.
    fn tree() -> TreeView {
        let mut t = TreeView::new(Path::new("/r"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub("/", "r")]));
        t.loaded(
            Path::new("/r"),
            Ok(vec![sub("/r", "fav"), sub("/r", "plain")]),
        );
        let favs = Hotlist::from_entries(vec![HotEntry::dir("/r/fav", None)]);
        t.set_places(&favs.places(), &[PathBuf::from("/r/plain")]);
        t.favorites = favs.marks();
        t
    }

    fn draw(t: &mut TreeView, w: u16, h: u16) -> Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| render(f, t, &theme(), "Esc", false, &Footer::default()))
            .unwrap();
        term.backend().buffer().clone()
    }

    fn lines(b: &Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| (0..b.area.width).map(|x| b[(x, y)].symbol()).collect())
            .collect()
    }

    fn cell_of(b: &Buffer, needle: &str) -> (u16, u16) {
        for (y, l) in lines(b).iter().enumerate() {
            if let Some(i) = l.find(needle) {
                return (l[..i].chars().count() as u16, y as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{}", lines(b).join("\n"));
    }

    #[test]
    fn the_tree_marks_favorite_folders_and_favorite_places() {
        let b = draw(&mut tree(), 40, 14);
        let all = lines(&b).join("\n");
        let at = cell_of(&b, "[+] ★fav");
        assert_eq!(b[(at.0 + 4, at.1)].fg, theme().favorite, "star");
        assert_eq!(b[(at.0 + 5, at.1)].fg, theme().favorite, "name");
        assert!(all.contains("[+] plain"), "{all}");
        // the row under the favorites heading, and no other place row
        let fav_path = crate::ui::tilde_path(Path::new("/r/fav"));
        assert!(all.contains(&format!("│★ {fav_path}")), "{all}");
        let plain = crate::ui::tilde_path(Path::new("/r/plain"));
        assert!(all.contains(&format!("│  {plain}")), "{all}");
    }

    #[test]
    fn the_cursor_colors_win_in_the_tree() {
        let mut t = tree();
        t.cursor = PathBuf::from("/r/fav");
        let b = draw(&mut t, 40, 14);
        let at = cell_of(&b, "[+] ★fav");
        assert_eq!(b[(at.0 + 5, at.1)].fg, theme().cursor_fg);
        assert_eq!(b[(at.0 + 5, at.1)].bg, theme().cursor_bg);
    }

    #[test]
    fn a_folder_has_the_favorite_color_only_with_its_star() {
        for w in 8..24u16 {
            let b = draw(&mut tree(), w, 14);
            for (y, line) in lines(&b).iter().enumerate() {
                let colored = (0..w).any(|x| b[(x, y as u16)].fg == theme().favorite);
                assert!(!colored || line.contains('★'), "{w}: {line}");
            }
        }
    }

    #[test]
    fn the_matches_beside_the_tree_are_marked() {
        let mut t = tree();
        t.search_open();
        t.search_edit(|s, c| {
            s.push('a');
            *c = 1;
        });
        let b = draw(&mut t, 80, 14);
        let all = lines(&b).join("\n");
        let right: String = lines(&b)
            .iter()
            .map(|l| l.chars().skip(40).collect::<String>() + "\n")
            .collect();
        assert!(right.contains("★fav"), "{all}");
        assert!(!right.contains("★plain"), "{all}");
    }
}

#[cfg(test)]
mod split_tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use ratatui::backend::TestBackend;
    use unicode_width::UnicodeWidthStr;

    const SEP: char = std::path::MAIN_SEPARATOR;

    fn theme() -> crate::theme::Theme {
        crate::theme::builtin("mdir").unwrap()
    }

    /// A whole-disk search for `d` that found `n` folders `/x/dNNNN/leaf`.
    fn found_tree(n: usize) -> TreeView {
        let mut t = TreeView::new(Path::new("/x"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub_at("/", "x")]));
        t.loaded(
            Path::new("/x"),
            Ok((0..n).map(|i| sub_at("/x", &format!("d{i:04}"))).collect()),
        );
        t.search_open();
        t.search_toggle_scope();
        t.search_edit(|s, c| {
            s.push('d');
            *c = 1;
        });
        t.search_found_push(
            (0..n)
                .map(|i| PathBuf::from(format!("/x/d{i:04}/leaf")))
                .collect(),
        );
        t
    }

    fn footer(count: &str, searching: bool, note: Option<&str>) -> Footer {
        Footer {
            note: note.map(Into::into),
            search: Some(SearchLine {
                query: "d".into(),
                caret: 1,
                count: count.into(),
                searching,
            }),
        }
    }

    fn draw(t: &mut TreeView, w: u16, h: u16, f: &Footer) -> ratatui::buffer::Buffer {
        let mut term = ratatui::Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|fr| render(fr, t, &theme(), "Esc", false, f))
            .unwrap();
        term.backend().buffer().clone()
    }

    fn text(b: &ratatui::buffer::Buffer) -> Vec<String> {
        (0..b.area.height)
            .map(|y| {
                let mut row = String::new();
                let mut x = 0;
                while x < b.area.width {
                    let sym = b[(x, y)].symbol();
                    row.push_str(sym);
                    x += UnicodeWidthStr::width(sym).max(1) as u16;
                }
                row
            })
            .collect()
    }

    fn line(p: &str, home: Option<&str>, w: usize) -> (String, String) {
        hit_line(Path::new(p), home.map(Path::new), w)
    }

    #[test]
    fn the_split_needs_sixty_columns_and_gives_the_matches_half() {
        assert_eq!(split_widths(59), None);
        assert_eq!(split_widths(0), None);
        assert_eq!(split_widths(60), Some((30, 30)));
        assert_eq!(split_widths(78), Some((39, 39)));
        assert_eq!(split_widths(117), Some((59, 58)));
    }

    #[test]
    fn a_row_is_the_name_then_the_folder_it_is_in() {
        assert_eq!(
            line("/home/me/src/hdir", None, 40),
            ("hdir".into(), "/home/me/src".into())
        );
        assert_eq!(
            line("/home/me/src/hdir", Some("/home/me"), 40),
            ("hdir".into(), format!("~{SEP}src"))
        );
        // nothing above it: no folder part
        assert_eq!(line("/", None, 40).1, "");
        assert_eq!(line("/top", None, 40), ("top".into(), "/".into()));
    }

    #[test]
    fn a_long_folder_is_cut_on_the_left_at_a_separator_and_the_name_stays() {
        let (n, d) = line("/home/me/aaa/bbb/ccc/hdir", None, 20);
        assert_eq!((n.as_str(), d.as_str()), ("hdir", "…/aaa/bbb/ccc"));
        // in cells: Hangul is two wide
        let (n, d) = line("/홈/문서/자료실/프로젝트", None, 24);
        assert_eq!((n.as_str(), d.as_str()), ("프로젝트", "…/문서/자료실"));
        for w in 0..40 {
            for p in [
                "/홈/문서/자료실/프로젝트",
                "/home/me/aaa/bbb/ccc/hdir",
                "/a/b",
            ] {
                let (n, d) = line(p, None, w);
                let used = UnicodeWidthStr::width(n.as_str())
                    + if d.is_empty() {
                        0
                    } else {
                        2 + UnicodeWidthStr::width(d.as_str())
                    };
                assert!(used <= w, "{p} in {w}: {n:?} {d:?} is {used}");
            }
        }
    }

    #[test]
    fn a_name_that_does_not_fit_is_cut_and_leaves_no_room_for_the_folder() {
        let (n, d) = line("/a/아주긴폴더이름", None, 8);
        assert!(n.starts_with("아주긴…"), "{n:?}");
        assert!(UnicodeWidthStr::width(n.as_str()) <= 8);
        assert_eq!(d, "");
    }

    #[test]
    fn names_with_control_characters_cannot_reach_the_screen() {
        let (n, d) = line("/p\nq/a\nb\x1b[31m\"x\" y", None, 40);
        assert!(
            !n.chars().chain(d.chars()).any(char::is_control),
            "{n:?} {d:?}"
        );
        assert!(n.contains("\"x\" y"), "quotes and blanks stay: {n:?}");
        assert!(d.starts_with("/p?q"), "{d:?}");
    }

    #[cfg(windows)]
    #[test]
    fn drive_roots_and_shares_look_right() {
        assert_eq!(line(r"C:\", None, 30), (r"C:\".into(), "".into()));
        assert_eq!(
            line(r"C:\Users\a\proj", None, 14),
            ("proj".into(), r"…\a".into())
        );
        assert_eq!(
            line(r"\\srv\share\a\b", None, 40),
            ("b".into(), r"\\srv\share\a".into())
        );
        assert_eq!(line(r"\\?\C:\a\b", None, 40), ("b".into(), r"C:\a".into()));
        assert_eq!(line(r"D:\x", None, 40), ("x".into(), r"D:\".into()));
    }

    #[test]
    fn the_title_says_where_the_current_match_is() {
        with_lang(Lang::En, || {
            assert_eq!(hits_title(Some(2), 1000), "Found folders 3/1000");
            assert_eq!(hits_title(None, 12), "Found folders 12");
            assert_eq!(hits_title(None, 0), "Found folders 0");
        });
        with_lang(Lang::Ko, || {
            assert_eq!(hits_title(Some(0), 3), "찾은 폴더 1/3");
        });
    }

    #[test]
    fn the_window_follows_the_current_match_to_both_ends_and_wraps() {
        let mut t = found_tree(1000);
        let w = t.hit_window(10);
        assert_eq!(
            (w.total, w.current, w.top, w.paths.len()),
            (1000, Some(0), 0, 10)
        );
        assert_eq!(w.paths[0], Path::new("/x/d0000/leaf"));
        t.search_step(-1); // wraps to the last
        let w = t.hit_window(10);
        assert_eq!((w.current, w.top), (Some(999), 990));
        assert_eq!(w.paths.last().unwrap(), Path::new("/x/d0999/leaf"));
        t.search_step(1); // and back to the first
        let w = t.hit_window(10);
        assert_eq!((w.current, w.top), (Some(0), 0));
        // a step inside the window does not scroll it; one past the end does
        for _ in 0..10 {
            t.search_step(1);
        }
        let w = t.hit_window(10);
        assert_eq!((w.current, w.top), (Some(10), 1));
        // fewer rows than the height: all of them, from the top
        let mut few = found_tree(3);
        assert_eq!(few.hit_window(10).paths.len(), 3);
        assert_eq!(few.hit_window(0).paths.len(), 0);
    }

    #[test]
    fn drawing_builds_only_the_visible_rows_and_does_no_search_work() {
        let mut t = found_tree(1000);
        let f = footer("1/1000+", false, None);
        draw(&mut t, 100, 24, &f);
        let (scans, folds, builds) = (t.search_scans(), t.search_folds(), t.builds.get());
        let built = t.search_hit_rows();
        assert!(built > 0 && built <= 22, "{built} rows for a 22-line list");
        for _ in 0..5 {
            draw(&mut t, 100, 24, &f);
            t.search_page(1);
            draw(&mut t, 100, 24, &f);
        }
        assert_eq!(
            (t.search_scans(), t.search_folds()),
            (scans, folds),
            "no search work per frame or page"
        );
        assert!(
            t.builds.get() <= builds + 10,
            "rows are not rebuilt per frame"
        );
        assert!(t.search_hit_rows() <= built + 10 * 22);
    }

    #[test]
    fn a_page_is_the_height_of_the_list_stops_at_the_ends_and_lands_once() {
        let mut t = found_tree(1000);
        t.take_reads();
        draw(&mut t, 100, 24, &footer("", false, None));
        let rows = t.search_hit_rows(); // the list as it was drawn
        assert!((15..=22).contains(&rows), "{rows}");
        let before = t.search_status().0;
        assert_eq!(before, 1);
        t.search_page(1);
        assert_eq!(t.search_status().0, before + rows, "a page is the list");
        assert!(
            t.take_reads().len() <= 3,
            "one landing, not a step per match passed"
        );
        t.search_page(-1);
        assert_eq!(t.search_status().0, before);
        t.search_page(-1);
        assert_eq!(t.search_status().0, 1, "no wrapping at the start");
        for _ in 0..1000 / rows + 2 {
            t.search_page(1);
        }
        assert_eq!(t.search_status().0, 1000, "no wrapping at the end");
        assert_eq!(t.cursor(), Path::new("/x/d0999/leaf"));
    }

    #[test]
    fn results_that_arrive_while_the_list_is_open_do_not_move_it() {
        let mut t = found_tree(5);
        t.search_step(1);
        t.search_step(1);
        let w = t.hit_window(10);
        assert_eq!((w.total, w.current), (5, Some(2)));
        t.search_found_push(
            (5..1000)
                .map(|i| PathBuf::from(format!("/x/d{i:04}/leaf")))
                .collect(),
        );
        let w = t.hit_window(10);
        assert_eq!((w.total, w.current, w.top), (1000, Some(2), 0));
        assert_eq!(w.paths.len(), 10);
        assert_eq!(t.cursor(), Path::new("/x/d0002/leaf"));
    }

    #[test]
    fn a_fuzzy_search_lists_its_hits_best_first() {
        let mut t = TreeView::new(Path::new("/x"));
        t.wanted();
        t.search_open();
        t.search_toggle_scope();
        t.search_toggle_fuzzy();
        t.search_edit(|s, c| {
            s.push_str("lf");
            *c = 2;
        });
        t.search_found_push_scored(vec![
            (10, PathBuf::from("/x/low")),
            (90, PathBuf::from("/x/high")),
        ]);
        let w = t.hit_window(10);
        assert_eq!(w.paths, [PathBuf::from("/x/high"), PathBuf::from("/x/low")]);
        t.search_fuzzy_land();
        assert_eq!(t.hit_window(10).current, Some(0));
    }

    #[test]
    fn the_opened_folders_scope_lists_its_matches_in_row_order() {
        let mut t = TreeView::new(Path::new("/home/me"));
        t.wanted();
        let sub = |n: &str| Sub {
            name: n.into(),
            path: Path::new("/home/me").join(n),
            link: false,
        };
        t.loaded(Path::new("/"), Ok(vec![sub_at("/", "home")]));
        t.loaded(Path::new("/home"), Ok(vec![sub_at("/home", "me")]));
        t.loaded(
            Path::new("/home/me"),
            Ok(vec![sub("alpha"), sub("beta"), sub("alpine")]),
        );
        t.search_open();
        assert!(!t.search_split(), "no query: no list");
        t.search_edit(|s, c| {
            s.push_str("alp");
            *c = 3;
        });
        assert!(t.search_split());
        let w = t.hit_window(10);
        assert_eq!(
            w.paths,
            [
                PathBuf::from("/home/me/alpha"),
                PathBuf::from("/home/me/alpine")
            ]
        );
        assert_eq!(w.current, Some(0));
        t.search_step(1);
        assert_eq!(t.hit_window(10).current, Some(1));
        t.search_page(-1);
        assert_eq!(t.hit_window(10).current, Some(0));
        t.search_page(1);
        assert_eq!(t.cursor(), Path::new("/home/me/alpine"));
    }

    fn sub_at(parent: &str, name: &str) -> Sub {
        Sub {
            name: name.into(),
            path: Path::new(parent).join(name),
            link: false,
        }
    }

    #[test]
    fn the_screen_splits_in_half_at_80_and_120_columns() {
        for (w, h) in [(80u16, 24u16), (120, 30)] {
            let mut t = found_tree(3);
            let b = draw(&mut t, w, h, &footer("1/3", false, None));
            let rows = text(&b);
            let left = (w as usize - 2) - (w as usize - 2) / 2;
            let div = 1 + left;
            assert_eq!(b[(div as u16, 1)].symbol(), "│", "{w}: divider\n{rows:#?}");
            assert_eq!(b[(div as u16, 5)].symbol(), "│");
            let right: String = rows[1].chars().skip(div + 1).collect();
            assert!(
                right.starts_with("찾은 폴더 1/3") || right.starts_with("Found"),
                "{right}"
            );
            assert!(
                rows[2].contains("leaf") && rows[2].contains("/x/d0000"),
                "{}",
                rows[2]
            );
            // the tree is on the left, with the same folder
            let l: String = rows[2].chars().take(div).collect();
            assert!(l.contains('x'), "{l}");
        }
    }

    #[test]
    fn english_titles_and_rows() {
        with_lang(Lang::En, || {
            let mut t = found_tree(3);
            let b = draw(&mut t, 80, 24, &footer("1/3", false, None));
            let rows = text(&b);
            assert!(rows[1].contains("Found folders 1/3"), "{}", rows[1]);
        });
    }

    #[test]
    fn narrow_screens_keep_the_plain_tree() {
        for w in [50u16, 61] {
            let mut t = found_tree(3);
            let rows = text(&draw(&mut t, w, 20, &footer("1/3", false, None)));
            assert!(
                !rows
                    .iter()
                    .any(|r| r.contains("찾은 폴더") || r.contains("Found")),
                "{w}: {rows:#?}"
            );
        }
        let mut t = found_tree(3);
        let rows = text(&draw(&mut t, 62, 20, &footer("1/3", false, None)));
        assert!(
            rows.iter()
                .any(|r| r.contains("찾은 폴더") || r.contains("Found"))
        );
    }

    #[test]
    fn both_panes_show_the_current_match() {
        let mut t = found_tree(1000);
        for _ in 0..500 {
            t.search_step(1);
        }
        let b = draw(&mut t, 100, 24, &footer("501/1000", false, None));
        let rows = text(&b);
        let tree_side: Vec<String> = rows.iter().map(|r| r.chars().take(50).collect()).collect();
        let list_side: Vec<String> = rows.iter().map(|r| r.chars().skip(51).collect()).collect();
        assert!(
            tree_side.iter().any(|r| r.contains("d0500")),
            "{tree_side:#?}"
        );
        let y = list_side
            .iter()
            .position(|r| r.contains("leaf") && r.contains("/x/d0500"))
            .unwrap_or_else(|| panic!("{list_side:#?}"));
        // the row is highlighted
        assert_eq!(b[(52, y as u16)].bg, theme().cursor_bg);
        assert_ne!(b[(52, 1)].bg, theme().cursor_bg);
        assert!(list_side[1].contains("501/1000"));
    }

    #[test]
    fn hangul_and_long_paths_stay_inside_their_pane() {
        let mut t = TreeView::new(Path::new("/x"));
        t.wanted();
        t.search_open();
        t.search_toggle_scope();
        t.search_edit(|s, c| {
            s.push('프');
            *c = 1;
        });
        t.search_found_push(vec![PathBuf::from(
            "/x/아주아주긴폴더/또긴폴더이름/더더더더긴/그리고/프로젝트 문서 \"사본\"",
        )]);
        let b = draw(&mut t, 80, 24, &footer("1/1", false, None));
        let rows = text(&b);
        for r in &rows {
            assert_eq!(UnicodeWidthStr::width(r.as_str()), 80, "{r:?}");
        }
        let y = rows
            .iter()
            .position(|r| r.contains("프로젝트 문서"))
            .unwrap();
        assert!(rows[y].contains('…'), "{}", rows[y]);
        assert!(rows[y].ends_with('│'), "inside the border: {}", rows[y]);
    }

    #[test]
    fn an_empty_list_says_none_or_that_it_is_still_looking() {
        with_lang(Lang::En, || {
            let mut t = found_tree(0);
            let rows = text(&draw(&mut t, 80, 24, &footer("0", false, None)));
            assert!(rows[2].contains("None"), "{}", rows[2]);
            let rows = text(&draw(&mut t, 80, 24, &footer("0", true, None)));
            assert!(rows[2].contains("Searching"), "{}", rows[2]);
        });
        with_lang(Lang::Ko, || {
            let mut t = found_tree(0);
            let rows = text(&draw(&mut t, 80, 24, &footer("0", false, None)));
            assert!(rows[2].contains("없음"), "{}", rows[2]);
            let rows = text(&draw(&mut t, 80, 24, &footer("0", true, None)));
            assert!(rows[2].contains("찾는 중"), "{}", rows[2]);
        });
    }

    #[test]
    fn the_note_and_the_search_line_keep_the_whole_width() {
        let mut t = found_tree(3);
        let rows = text(&draw(
            &mut t,
            100,
            24,
            &footer("1/3", false, Some("Showing the first 1000 matches (limit)")),
        ));
        assert!(
            rows[21].starts_with("│Showing the first 1000 matches (limit)"),
            "{}",
            rows[21]
        );
        assert!(rows[22].starts_with("│/d"), "{}", rows[22]);
        assert!(rows[23].contains("Esc"));
        assert!(!rows[21].contains('│') || rows[21].matches('│').count() == 2);
    }

    #[test]
    fn enter_and_esc_leave_the_plain_tree() {
        for accept in [true, false] {
            let mut t = found_tree(3);
            assert!(t.search_split());
            if accept {
                t.search_accept();
            } else {
                t.search_cancel();
            }
            assert!(!t.search_split());
            let rows = text(&draw(&mut t, 100, 24, &Footer::default()));
            assert!(
                !rows
                    .iter()
                    .any(|r| r.contains("찾은 폴더") || r.contains("Found"))
            );
            assert!(
                (1..22).all(|y| rows[y].chars().nth(50) != Some('│')),
                "{rows:#?}"
            );
        }
    }

    #[test]
    fn tiny_screens_do_not_panic() {
        for (w, h) in [(0, 0), (1, 1), (62, 2), (62, 3), (100, 4), (70, 1)] {
            let mut t = found_tree(30);
            draw(&mut t, w, h, &footer("1/30", true, Some("note")));
        }
    }

    /// `/`, `/a`, `/a/b`: the cursor on `/a/b`.
    fn nested() -> TreeView {
        let mut t = TreeView::new(Path::new("/a/b"));
        t.wanted();
        t.loaded(Path::new("/"), Ok(vec![sub_at("/", "a")]));
        t.loaded(Path::new("/a"), Ok(vec![sub_at("/a", "b")]));
        t.loaded(Path::new("/a/b"), Ok(vec![sub_at("/a/b", "c")]));
        t
    }

    #[test]
    fn backspace_goes_to_the_parent_even_from_an_open_folder_and_closes_nothing() {
        let mut t = nested();
        assert!(t.is_expanded(Path::new("/a/b")));
        t.go_parent();
        assert_eq!(t.cursor(), Path::new("/a"));
        assert!(t.is_expanded(Path::new("/a/b")), "nothing was collapsed");
        assert!(t.is_expanded(Path::new("/a")));
        t.go_parent();
        assert_eq!(t.cursor(), Path::new("/"));
        t.go_parent(); // the root: nowhere to go
        assert_eq!(t.cursor(), Path::new("/"));
        assert!(t.is_expanded(Path::new("/")));
        // on a closed folder too
        let mut t = nested();
        t.move_by(1); // c
        assert_eq!(t.cursor(), Path::new("/a/b/c"));
        t.go_parent();
        assert_eq!(t.cursor(), Path::new("/a/b"));
    }

    #[test]
    fn backspace_on_a_favorites_row_does_nothing() {
        let mut t = nested();
        t.set_places(&[(PathBuf::from("/fav/one"), None)], &[]);
        t.move_by(-100);
        assert!(t.on_place.is_some());
        let before = t.cursor().to_path_buf();
        let rev = t.rev.get();
        t.go_parent();
        assert_eq!(t.cursor(), before);
        assert!(t.on_place.is_some());
        assert_eq!(t.rev.get(), rev);
    }
}
