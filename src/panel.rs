//! Panel state: directory loading, sorting, hidden toggle (pure logic, no UI).

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use crate::loader::LoadResult;
use crate::vfs::Location;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    Parent,
    Dir,
    File,
    Symlink { target_is_dir: bool },
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Lossy display name.
    pub name: String,
    /// Exact filesystem name; use for all path joins and identity checks.
    pub os_name: OsString,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub mode: u32,
    pub hidden: bool,
    /// Metadata only the column views need.
    pub extra: Extra,
}

/// Listing metadata for the Classic custom columns, gathered by the loader
/// worker (never at draw time). Blank where a source cannot tell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Extra {
    /// Symlink target as written in the link.
    pub link: Option<Box<str>>,
    /// Owner user id (from the `lstat`); unix local listings only.
    pub uid: Option<u32>,
    /// Owner name (the number when it has none), only while some column set
    /// shows `owner`. It may come after the listing.
    pub owner: Option<crate::owner::OwnerName>,
    /// No permission bits are known (an archive entry without a mode), as
    /// opposed to a real mode 000.
    pub no_mode: bool,
    /// The listing has no size for this entry (an archive link) rather
    /// than a real size of 0.
    pub no_size: bool,
    /// Windows file attribute bits of a local listing; 0 elsewhere.
    pub attrs: u32,
}

impl Extra {
    /// The owner name, if it is known by now.
    pub fn owner_name(&self) -> Option<std::sync::Arc<str>> {
        self.owner.as_ref()?.get()
    }
}

/// What a panel's list is ordered by. Folders stay above files and `..` on
/// top whatever the order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SortKey {
    #[default]
    Name,
    /// Extension, then name; no extension first.
    Ext,
    /// Biggest first.
    Size,
    /// Newest first.
    Time,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    /// The other way round.
    pub reverse: bool,
}

impl SortKey {
    pub const ALL: [SortKey; 4] = [SortKey::Name, SortKey::Ext, SortKey::Size, SortKey::Time];

    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => crate::i18n::t("이름", "Name"),
            SortKey::Ext => crate::i18n::t("확장자", "Extension"),
            SortKey::Size => crate::i18n::t("크기", "Size"),
            SortKey::Time => crate::i18n::t("날짜", "Date"),
        }
    }
}

impl Sort {
    /// `크기↓`: the key and which way it runs (`↓` biggest, newest or Z
    /// first).
    pub fn label(self) -> String {
        let down = matches!(self.key, SortKey::Size | SortKey::Time) != self.reverse;
        format!("{}{}", self.key.label(), if down { "↓" } else { "↑" })
    }
}

/// How the entries of a panel are named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Names {
    /// By their name in the folder.
    Folder,
    /// A list: by their path below the folder.
    Below,
    /// A list from the whole computer: by their full path.
    Anywhere,
}

/// [`Panel::key_of`] for a panel in folder `cwd`.
pub fn selection_key(names: Names, cwd: &Path, path: &Path) -> Option<OsString> {
    // (on Windows the path may be spelled `\\?\`, the folder not)
    let shown = crate::platform::shown_path;
    match names {
        Names::Folder => {
            let here = crate::platform::is_in(path, cwd);
            path.file_name().filter(|_| here).map(OsString::from)
        }
        Names::Below => {
            let rel = match path.strip_prefix(cwd) {
                Ok(rel) => rel.to_path_buf(),
                Err(_) => shown(path).strip_prefix(shown(cwd)).ok()?.to_path_buf(),
            };
            (!rel.as_os_str().is_empty()).then(|| rel.into_os_string())
        }
        Names::Anywhere => Some(shown(path).into_os_string()),
    }
}

/// What a selection rule sees of an entry: a folder has no usable size.
pub(crate) fn subject(e: &Entry) -> crate::pattern::Subject<'_> {
    let dir = is_dirlike(e);
    // a link's own size and time (lstat) say nothing about the file it names
    let link = matches!(e.kind, EntryKind::Symlink { .. });
    crate::pattern::Subject {
        name: &e.name,
        is_dir: dir,
        size: (!dir && !link && !e.extra.no_size).then_some(e.size),
        mtime: if link { None } else { e.modified },
    }
}

/// A folder, or a link to one.
fn is_dirlike(e: &Entry) -> bool {
    matches!(
        e.kind,
        EntryKind::Dir
            | EntryKind::Symlink {
                target_is_dir: true
            }
    )
}

/// The groups of a listing, in the order shown: `..`, folders, files.
fn group_of(e: &Entry) -> u8 {
    match e.kind {
        EntryKind::Parent => 0,
        _ if is_dirlike(e) => 1,
        _ => 2,
    }
}

/// Where `e` belongs in a listing sorted by `key`, not reversed: its group
/// first. No two entries of a folder have the same place.
fn place_of(e: &Entry, key: SortKey) -> (u8, u128, String, String, OsString) {
    let (num, text) = match key {
        SortKey::Name => (0u128, String::new()),
        SortKey::Ext => {
            let ext = match e.name.rfind('.') {
                Some(i) if i > 0 && !is_dirlike(e) => e.name[i + 1..].to_lowercase(),
                _ => String::new(),
            };
            (0, ext)
        }
        // a folder's own size means nothing here: folders go by name
        SortKey::Size if is_dirlike(e) => (0, String::new()),
        SortKey::Size => (u128::from(u64::MAX - e.size), String::new()),
        SortKey::Time => {
            let t = e
                .modified
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (u128::MAX - t, String::new())
        }
    };
    (
        group_of(e),
        num,
        text,
        e.name.to_lowercase(),
        e.os_name.clone(),
    )
}

/// Order `entries` by `sort`: `..` first, then folders, then files.
pub fn sort_entries(entries: &mut [Entry], sort: Sort) {
    // one key per entry (a big folder is not lowercased per comparison)
    entries.sort_by_cached_key(|e| place_of(e, sort.key));
    if sort.reverse {
        // within each group: `..`, folders and files keep their places
        let mut start = 0;
        while start < entries.len() {
            let g = group_of(&entries[start]);
            let end = start
                + entries[start..]
                    .iter()
                    .take_while(|e| group_of(e) == g)
                    .count();
            entries[start..end].reverse();
            start = end;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnterResult {
    Entered,
    Opened(PathBuf),
    Nothing,
}

/// Result of starting an async Enter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncEnter {
    /// A directory load was started; hand the request to the loader.
    Load(LoadRequest),
    Opened(PathBuf),
    Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadKind {
    Enter,
    Parent,
    Reload,
}

/// An in-flight directory load for a panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadRequest {
    pub id: u64,
    pub dir: PathBuf,
    /// Entry to put the cursor on once loaded.
    pub focus: Option<OsString>,
    pub kind: LoadKind,
    /// Where `dir` is read from when that is not where the panel is now
    /// (into or out of an archive); taken over once the load lands, so a
    /// failed load leaves the panel as it was.
    pub location: Option<Location>,
    /// Started by the folder watcher, not by the user: nothing shows that
    /// it is loading.
    pub quiet: bool,
}

/// An entry that left the folder a panel moves up to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vanished {
    pub name: OsString,
    /// A file (an archive the panel was inside), not a folder.
    pub file: bool,
}

/// What jobs took away from around a panel ([`Panel::watch_removed`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct Removed {
    paths: Vec<PathBuf>,
    /// The first load started since. A reload from then on that succeeds
    /// shows the folder is still there; a navigation, that it was left.
    load: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Panel {
    /// Where `cwd` lives. Remote paths are byte strings stored as `PathBuf`
    /// (unix); never hand them to local filesystem calls.
    pub location: Location,
    pub cwd: PathBuf,
    /// What is shown: the listing, narrowed by the filter when one is set.
    pub entries: Vec<Entry>,
    /// The whole listing while a filter is set (empty otherwise: `entries`
    /// is the whole listing then). Only [`Panel::set_listing`] and the
    /// filter methods write it.
    pub(crate) all: Vec<Entry>,
    /// The quick filter text (never empty).
    pub(crate) filter: Option<String>,
    /// The filter text is being typed: entries it hides stay selected until
    /// it is committed ([`Panel::commit_filter`]).
    pub(crate) editing: bool,
    pub cursor: usize,
    pub scroll: usize,
    pub show_hidden: bool,
    pub selected: HashSet<OsString>,
    pub error: Option<String>,
    /// Set while a background load is pending; the old listing stays visible.
    pub loading: Option<LoadRequest>,
    /// A task finished while a navigation load was in flight; reload once it lands.
    pub reload_after_load: bool,
    /// The entry the last `Enter` load was to put the cursor on, when the
    /// folder no longer has it (the app says so, once).
    pub focus_missed: Option<OsString>,
    /// `(available, total)` bytes where a local listing came from.
    pub space: Option<(u64, u64)>,
    /// [`Listed::env_file`] of the listing.
    pub env_file: Option<bool>,
    /// How the list is ordered; kept across folders.
    pub sort: Sort,
    /// Id of the load whose listing is shown: a disk space answer for an
    /// earlier visit of the same folder is not taken.
    pub shown_load: Option<u64>,
    /// Index of the Classic column set this panel shows (0 = the default);
    /// kept for the session only.
    pub col_set: usize,
    /// Git badges of the entries (local folders only; see [`crate::gitstat`]),
    /// kept by the app's viewport fetcher.
    pub marks: crate::fetcher::Notes<crate::gitstat::Badge>,
    /// Bumped whenever a new listing is put in (the viewport fetcher's
    /// generation: its answers belong to one listing).
    pub listing_gen: u64,
    /// The moment time conditions of the filter are measured from: set
    /// with the filter text, so a reload does not move the threshold (and
    /// hide selected entries behind the user's back).
    pub(crate) filter_now: SystemTime,
    pub(crate) removed: Option<Removed>,
}

impl Panel {
    pub fn new(path: impl Into<PathBuf>) -> Panel {
        let path = path.into();
        // the exact spelling first: `foo.` canonicalized plainly is `foo`
        let path = crate::platform::exact(&path);
        let cwd = crate::platform::canonicalize(&path).unwrap_or(path);
        let mut panel = Panel {
            location: Location::Local,
            cwd,
            entries: Vec::new(),
            all: Vec::new(),
            filter: None,
            filter_now: SystemTime::now(),
            editing: false,
            cursor: 0,
            scroll: 0,
            show_hidden: false,
            selected: HashSet::new(),
            error: None,
            loading: None,
            reload_after_load: false,
            focus_missed: None,
            space: None,
            env_file: None,
            shown_load: None,
            col_set: 0,
            marks: Default::default(),
            listing_gen: 0,
            sort: Sort::default(),
            removed: None,
        };
        panel.reload();
        panel
    }

    /// Re-read `cwd`, keeping the cursor by [`crate::keep`] and pruning
    /// selections that no longer exist in the listing.
    pub fn reload(&mut self) {
        self.loading = None;
        let read = if self.is_list() {
            crate::vfs::Vfs::list(&self.list_vfs(), &self.cwd, self.show_hidden)
        } else {
            read_listing(&self.cwd, self.show_hidden)
        };
        match read {
            Ok(listing) => {
                self.removed = None;
                self.keeping_cursor(None, |p| p.apply_listing(listing));
                if !self.is_list() {
                    self.space = crate::platform::disk_space(&self.cwd);
                }
            }
            Err(msg) => {
                // Keep the last good listing and selection; only report the error.
                if self.listing_is_empty() {
                    self.set_listing(parent_only(&self.cwd));
                }
                self.error = Some(msg);
            }
        }
    }

    /// Run `put`, which replaces what is shown: the cursor stays on its
    /// entry or goes to a neighbour ([`crate::keep`]), on the same screen
    /// row. `focus`: an entry to put it on instead, when it is listed.
    ///
    /// This runs on the UI thread for every reload: the old listing is moved
    /// aside, not copied, and names are gathered only when the entry under
    /// the cursor is gone.
    fn keeping_cursor(&mut self, focus: Option<OsString>, put: impl FnOnce(&mut Panel)) {
        let (at, scroll) = (self.cursor, self.scroll);
        // (`put` replaces the listing without reading the one shown)
        let old = std::mem::take(&mut self.entries);
        put(self);
        let on = old.get(at).map(|e| e.os_name.as_os_str());
        let index_of = |list: &[Entry], n: &OsStr| list.iter().position(|e| e.os_name == n);
        let focus = focus.filter(|n| on != Some(n.as_os_str()));
        if let Some(i) = focus.and_then(|n| index_of(&self.entries, &n)) {
            self.cursor = i;
            self.scroll = scroll.min(i);
        } else {
            let same = on.and_then(|n| match self.entries.get(at) {
                Some(e) if e.os_name == n => Some(at),
                _ => index_of(&self.entries, n),
            });
            self.cursor = same.unwrap_or_else(|| {
                fn names(list: &[Entry]) -> Vec<&OsStr> {
                    list.iter().map(|e| e.os_name.as_os_str()).collect()
                }
                crate::keep::cursor(&names(&old), at, &names(&self.entries), self.top_rows())
            });
            self.scroll = crate::keep::scroll(at, scroll, self.cursor);
        }
        self.prune_selection();
    }

    /// The rows `..` takes at the top of the list.
    fn top_rows(&self) -> usize {
        usize::from(self.entries.first().map(|e| &e.kind) == Some(&EntryKind::Parent))
    }

    /// Jobs deleted or moved away `gone`. Should this panel's folder turn
    /// out to be among them, it goes to the folder above
    /// ([`Panel::take_folder_above`]). Forgotten when a load started from
    /// now on succeeds.
    pub fn watch_removed(&mut self, gone: &[PathBuf]) {
        let loading = self.loading.as_ref().map(|r| r.dir.as_path());
        let near: Vec<PathBuf> = gone
            .iter()
            .filter(|p| {
                std::iter::once(self.cwd.as_path())
                    .chain(loading)
                    .any(|dir| crate::platform::within(dir, p))
            })
            .cloned()
            .collect();
        if near.is_empty() {
            return;
        }
        let removed = self.removed.get_or_insert_default();
        for p in near {
            if !removed.paths.contains(&p) {
                removed.paths.push(p);
            }
        }
        removed.load = None;
    }

    /// Whether a job may have taken this panel's folder away.
    pub fn may_be_gone(&self) -> bool {
        self.removed.as_ref().is_some_and(|r| {
            let within = |p| crate::platform::within(&self.cwd, p);
            r.paths.iter().any(|p| within(p))
        })
    }

    /// This panel's folder could not be read: the folder to show instead and
    /// what vanished from it, when a job took the folder away.
    pub fn take_folder_above(&mut self) -> Option<(PathBuf, Vanished)> {
        let removed = self.removed.take()?;
        let gone = removed
            .paths
            .iter()
            .filter(|p| crate::platform::within(&self.cwd, p))
            .min_by_key(|p| p.components().count())?;
        let file = matches!(&self.location, Location::Archive(s) if s.path == *gone);
        let name = gone.file_name()?.to_os_string();
        Some((gone.parent()?.to_path_buf(), Vanished { name, file }))
    }

    /// Put the cursor where `gone`, no longer listed, would be: the next
    /// entry in the order shown, else the one before. Where the order cannot
    /// tell (by date, a file by size, a list of found files): `..`, so that a
    /// key pressed too soon does not act on an entry nobody chose.
    ///
    /// The listing is in order, so this looks at a few entries only.
    pub fn cursor_where(&mut self, gone: &Vanished) {
        let Sort { key, reverse } = self.sort;
        if key == SortKey::Time || (key == SortKey::Size && gone.file) || self.is_list() {
            self.cursor = 0;
            return;
        }
        let gone = place_of(
            &Entry {
                name: gone.name.to_string_lossy().into_owned(),
                os_name: gone.name.clone(),
                kind: if gone.file {
                    EntryKind::File
                } else {
                    EntryKind::Dir
                },
                ..parent_entry()
            },
            key,
        );
        let next = self.entries.partition_point(|e| {
            let e = place_of(e, key);
            // (only the order within a group is reversed)
            if reverse && e.0 == gone.0 {
                e > gone
            } else {
                e < gone
            }
        });
        self.cursor = next.min(self.last_index());
    }

    fn apply_listing(&mut self, listing: Listed) {
        self.apply_listing_sorted(listing, Sort::default());
    }

    /// Show `entries`, which are in `sorted` order (by name when read here;
    /// a background load sorts on its worker).
    fn apply_listing_sorted(&mut self, listed: Listed, sorted: Sort) {
        let Listed {
            mut entries,
            skipped,
            env_file,
        } = listed;
        self.env_file = env_file;
        if sorted != self.sort {
            sort_entries(&mut entries, self.sort);
        }
        self.set_listing(entries);
        self.error = (skipped > 0).then(|| {
            crate::tr!(
                "{skipped}개 항목을 읽지 못함",
                "Could not read {skipped} items"
            )
        });
    }

    /// Point the panel at another location: the old listing, selection and any
    /// pending load are dropped; the caller starts a reload.
    pub fn set_location(&mut self, location: Location, cwd: PathBuf) {
        let local = matches!(location, Location::Local);
        self.location = location;
        self.cwd = if local {
            crate::platform::exact(&cwd)
        } else {
            cwd
        };
        self.entries.clear();
        self.all.clear();
        self.filter = None;
        self.editing = false;
        self.cursor = 0;
        self.scroll = 0;
        self.selected.clear();
        self.error = None;
        self.loading = None;
        self.reload_after_load = false;
        // maybe another disk: its own figure comes with its listing
        self.space = None;
        self.env_file = None;
        self.shown_load = None;
        self.removed = None;
    }

    /// Order the list by `sort` from now on, the cursor staying on its entry.
    pub fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
        let keep = self.current().map(|e| e.os_name.clone());
        sort_entries(self.listing_mut(), sort);
        if self.filter.is_some() {
            self.refilter();
        }
        if let Some(i) = keep.and_then(|n| self.entries.iter().position(|e| e.os_name == n)) {
            self.cursor = i;
        }
    }

    /// Show `listing` (narrowed by the filter, if any): the one place that
    /// replaces the listing.
    fn set_listing(&mut self, listing: Vec<Entry>) {
        self.listing_gen += 1;
        if self.filter.is_some() {
            self.all = listing;
            self.refilter();
        } else {
            self.entries = listing;
        }
    }

    /// The whole listing, sorted in place by the caller.
    fn listing_mut(&mut self) -> &mut Vec<Entry> {
        if self.filter.is_some() {
            &mut self.all
        } else {
            &mut self.entries
        }
    }

    fn listing_is_empty(&self) -> bool {
        if self.filter.is_some() {
            self.all.is_empty()
        } else {
            self.entries.is_empty()
        }
    }

    /// Derive `entries` from `all` and the filter; the cursor stays on its
    /// entry (or clamps) and entries no longer shown leave the selection.
    fn refilter(&mut self) {
        let Some(text) = self.filter.as_deref() else {
            return;
        };
        let keep = self.current().map(|e| e.os_name.clone());
        // a rule that does not parse (a condition still being typed) hides
        // nothing
        let rule = crate::pattern::Rule::parse(text).ok();
        let now = self.filter_now;
        self.entries = self
            .all
            .iter()
            .filter(|e| {
                e.kind == EntryKind::Parent
                    || rule.as_ref().is_none_or(|r| r.filters(&subject(e), now))
            })
            .cloned()
            .collect();
        self.settle_after_narrowing(keep);
    }

    fn settle_after_narrowing(&mut self, keep: Option<OsString>) {
        let found = keep.and_then(|n| self.entries.iter().position(|e| e.os_name == n));
        self.cursor = found.unwrap_or(self.cursor);
        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
        self.scroll = self.scroll.min(self.cursor);
        self.prune_selection();
    }

    /// Drop selected names that are not in the listing: not shown, or (while
    /// the filter is typed) not there at all.
    fn prune_selection(&mut self) {
        let list = if self.editing {
            &self.all
        } else {
            &self.entries
        };
        let present: HashSet<&OsStr> = list.iter().map(|e| e.os_name.as_os_str()).collect();
        self.selected.retain(|n| present.contains(n.as_os_str()));
    }

    /// The quick filter text, if one is set.
    pub fn filter(&self) -> Option<&str> {
        self.filter.as_deref()
    }

    /// Narrow the list to the entries matching `text` (see
    /// [`crate::pattern`]); empty text clears the filter.
    pub fn set_filter(&mut self, text: &str) {
        self.set_filter_at(text, SystemTime::now());
    }

    /// [`Panel::set_filter`] with the moment time conditions (`newer:7d`)
    /// count from. A reload keeps that moment: time filters are evaluated
    /// as of when the filter was typed.
    pub fn set_filter_at(&mut self, text: &str, now: SystemTime) {
        self.editing = false;
        self.apply_filter(text, now);
    }

    /// Like [`Panel::set_filter`] for text still being typed: hidden entries
    /// keep their selection until [`Panel::commit_filter`].
    pub fn preview_filter(&mut self, text: &str) {
        self.preview_filter_at(text, SystemTime::now());
    }

    /// [`Panel::preview_filter`] counting time conditions from `now`.
    pub fn preview_filter_at(&mut self, text: &str, now: SystemTime) {
        self.editing = true;
        self.apply_filter(text, now);
    }

    /// The typed filter is final: what it hides leaves the selection.
    pub fn commit_filter(&mut self) {
        self.editing = false;
        self.prune_selection();
    }

    fn apply_filter(&mut self, text: &str, now: SystemTime) {
        if text.trim().is_empty() {
            self.clear_filter();
            return;
        }
        if self.filter.is_none() {
            self.all = std::mem::take(&mut self.entries);
        }
        self.filter = Some(text.to_string());
        self.filter_now = now;
        self.refilter();
    }

    /// Show the whole list again.
    pub fn clear_filter(&mut self) {
        self.editing = false;
        if self.filter.is_none() {
            return;
        }
        let keep = self.current().map(|e| e.os_name.clone());
        self.filter = None;
        self.editing = false;
        self.entries = std::mem::take(&mut self.all);
        let found = keep.and_then(|n| self.entries.iter().position(|e| e.os_name == n));
        self.cursor = found.unwrap_or(self.cursor);
        self.cursor = self.cursor.min(self.entries.len().saturating_sub(1));
    }

    /// Forget the filter along with the listing it narrowed (a new folder).
    fn drop_filter(&mut self) {
        self.filter = None;
        self.editing = false;
        self.all.clear();
    }

    /// The full in-memory listing before the active quick filter narrows it
    /// (respects the panel's hidden-files setting).
    pub fn unfiltered_entries(&self) -> &[Entry] {
        if self.filter.is_some() {
            &self.all
        } else {
            &self.entries
        }
    }

    /// The filter text is not a valid rule (so the list is not narrowed).
    pub fn filter_invalid(&self) -> bool {
        self.filter_error().is_some()
    }

    /// Why the filter text is not a valid rule.
    pub fn filter_error(&self) -> Option<String> {
        self.filter
            .as_deref()
            .and_then(|t| crate::pattern::Rule::parse(t).err())
    }

    /// Select (or unselect) the shown entries matching the rule `text` (see
    /// [`crate::pattern::Rule`]) as of `now`; how many matched. Folders
    /// match only a rule that asks for them. A rule that does not parse is
    /// an error and changes nothing.
    pub fn select_matching(
        &mut self,
        text: &str,
        select: bool,
        now: SystemTime,
    ) -> Result<usize, String> {
        let rule = crate::pattern::Rule::parse(text)?;
        let mut n = 0;
        for e in &self.entries {
            if e.kind == EntryKind::Parent || !rule.selects(&subject(e), now) {
                continue;
            }
            n += 1;
            if select {
                self.selected.insert(e.os_name.clone());
            } else {
                self.selected.remove(&e.os_name);
            }
        }
        Ok(n)
    }

    /// Select (or unselect) the shown files with the cursor file's
    /// extension (none: the files without one); how many. `None` when the
    /// cursor is on a folder or `..`.
    pub fn select_same_extension(&mut self, select: bool) -> Option<usize> {
        let cur = self.current()?;
        if cur.kind == EntryKind::Parent || is_dirlike(cur) {
            return None;
        }
        let want = crate::pattern::extension(&cur.name);
        let mut n = 0;
        for e in &self.entries {
            if e.kind == EntryKind::Parent
                || is_dirlike(e)
                || crate::pattern::extension(&e.name) != want
            {
                continue;
            }
            n += 1;
            if select {
                self.selected.insert(e.os_name.clone());
            } else {
                self.selected.remove(&e.os_name);
            }
        }
        Some(n)
    }

    /// Select every shown item (files and folders, not `..`); when all of
    /// them already are, clear the selection instead. Returns how many are
    /// selected afterwards.
    pub fn select_all(&mut self) -> usize {
        let shown: Vec<OsString> = self
            .entries
            .iter()
            .filter(|e| e.kind != EntryKind::Parent)
            .map(|e| e.os_name.clone())
            .collect();
        let all = !shown.is_empty() && shown.iter().all(|n| self.selected.contains(n));
        self.selected.clear();
        if !all {
            self.selected.extend(shown);
        }
        self.selected.len()
    }

    /// Swap selected and unselected among the shown files (not folders).
    pub fn invert_selection(&mut self) {
        for e in &self.entries {
            if e.kind == EntryKind::Parent || is_dirlike(e) {
                continue;
            }
            if !self.selected.remove(&e.os_name) {
                self.selected.insert(e.os_name.clone());
            }
        }
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.reload();
    }

    /// The path of the item `name` in this panel's folder.
    pub fn path_of(&self, name: &OsStr) -> PathBuf {
        match self.location {
            Location::Local => crate::platform::join_exact(&self.cwd, name),
            // `name` is a path below the folder: any part may need it
            Location::List(_) => crate::platform::exact(&self.cwd.join(name)),
            // (`C:` below `/` of a server is no drive of this computer)
            Location::Remote(ref s) if s.is_sftp() => crate::sftp_panel::join(&self.cwd, name),
            // a remote or archive path is not read by Win32
            _ => self.cwd.join(name),
        }
    }

    /// The path of the listed entry `e`.
    pub fn entry_path(&self, e: &Entry) -> PathBuf {
        self.path_of(&e.os_name)
    }

    pub fn current(&self) -> Option<&Entry> {
        self.entries.get(self.cursor)
    }

    fn last_index(&self) -> usize {
        self.entries.len().saturating_sub(1)
    }

    pub fn move_up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_down(&mut self) {
        self.cursor = (self.cursor + 1).min(self.last_index());
    }

    pub fn page_up(&mut self, page: usize) {
        self.cursor = self.cursor.saturating_sub(page);
    }

    pub fn page_down(&mut self, page: usize) {
        self.cursor = self.cursor.saturating_add(page).min(self.last_index());
    }

    /// Index of the first non-folder entry when the shown listing has both at
    /// least one folder (besides `..`) and at least one file (`group_of == 2`).
    /// Returns `None` when no middle stop applies (empty, only `..`, only
    /// folders, only files, or an ungrouped listing).
    fn first_file_stop(&self) -> Option<usize> {
        if self.entries.len() < 2 {
            return None;
        }
        let idx = self.entries.partition_point(|e| group_of(e) < 2);
        if idx == 0 || idx >= self.entries.len() {
            return None;
        }
        if group_of(&self.entries[idx - 1]) != 1
            || group_of(&self.entries[idx]) != 2
            || group_of(self.entries.last()?) != 2
        {
            return None;
        }
        Some(idx)
    }

    pub fn home(&mut self) {
        self.cursor = match self.first_file_stop() {
            Some(first_file) if self.cursor > first_file => first_file,
            _ => 0,
        };
    }

    pub fn end(&mut self) {
        let last = self.last_index();
        self.cursor = match self.first_file_stop() {
            Some(first_file) if self.cursor < first_file => first_file,
            _ => last,
        };
    }

    /// Adjust `scroll` so the cursor lies within the visible window.
    pub fn ensure_visible(&mut self, height: usize) {
        if height == 0 {
            return;
        }
        if self.cursor < self.scroll {
            self.scroll = self.cursor;
        } else if self.cursor >= self.scroll + height {
            self.scroll = self.cursor + 1 - height;
        }
        self.scroll = crate::keep::end_scroll(self.scroll, self.entries.len(), height);
    }

    /// Change directory, reset view state; cursor lands on `focus` if present.
    /// If the target cannot be read, the current location is kept and only
    /// `error` is set.
    fn change_dir(&mut self, dir: PathBuf, focus: Option<&OsStr>) -> bool {
        self.loading = None;
        let dir = if matches!(self.location, Location::Local) {
            crate::platform::exact(&dir)
        } else {
            dir
        };
        let listing = match read_listing(&dir, self.show_hidden) {
            Ok(l) => l,
            Err(msg) => {
                self.error = Some(msg);
                return false;
            }
        };
        if self.is_list() {
            self.location = Location::Local;
        }
        self.cwd = dir;
        self.cursor = 0;
        self.scroll = 0;
        self.selected.clear();
        self.removed = None;
        self.drop_filter();
        self.apply_listing(listing);
        self.space = crate::platform::disk_space(&self.cwd);
        if let Some(i) = focus.and_then(|n| self.entries.iter().position(|e| e.os_name == n)) {
            self.cursor = i;
        }
        true
    }

    /// The filter text is being typed (the rows it hides stay selected).
    pub(crate) fn is_editing_filter(&self) -> bool {
        self.editing
    }

    /// Whether the panel shows a list of found files, not a folder.
    pub fn is_list(&self) -> bool {
        self.location.is_list()
    }

    /// Show `entries` (from [`crate::feed::entries_from_hits`]) as a list
    /// of found files below `cwd`; what was shown before is dropped.
    pub fn feed_list(&mut self, session: Arc<crate::feed::ListSession>, mut entries: Vec<Entry>) {
        sort_entries(&mut entries, self.sort);
        self.cwd = session.root.clone();
        self.location = Location::List(session);
        self.drop_filter();
        self.entries = entries;
        self.cursor = 0;
        self.scroll = 0;
        self.selected.clear();
        self.error = None;
        self.loading = None;
        self.reload_after_load = false;
        self.focus_missed = None;
        self.space = None;
        self.shown_load = None;
        self.removed = None;
        self.env_file = None;
    }

    /// The selection key of `path` in this panel: its name in a folder, its
    /// path below `cwd` in a list; `None` when it is not one of its entries.
    pub fn key_of(&self, path: &Path) -> Option<OsString> {
        selection_key(self.names(), &self.cwd, path)
    }

    pub fn names(&self) -> Names {
        match &self.location {
            Location::List(s) if s.whole => Names::Anywhere,
            Location::List(_) => Names::Below,
            _ => Names::Folder,
        }
    }

    /// A file of a list was renamed from `from` to `to`: its entry takes the
    /// new path (and name), keeping its place and its selection. Returns the
    /// entry's new key; `None` when it is no entry of this list.
    pub fn list_renamed(&mut self, from: &Path, to: &Path) -> Option<OsString> {
        if !self.is_list() {
            return None;
        }
        let (old, new) = (self.key_of(from)?, self.key_of(to)?);
        let mut all = self.entries.iter().chain(&self.all);
        let found = all.any(|e| e.os_name == old);
        self.list_moved(&[(from.to_path_buf(), to.to_path_buf())]);
        found.then_some(new)
    }

    /// Files and folders were renamed, all at once, from the first path of
    /// each pair to the second: the entries of this list (and what it shows
    /// from inside such a folder) take the new paths, and the selection too.
    pub fn list_moved(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        if !self.is_list() {
            return;
        }
        let to: std::collections::HashMap<PathBuf, PathBuf> = pairs
            .iter()
            .filter_map(|(f, t)| Some((self.key_of(f)?.into(), self.key_of(t)?.into())))
            .collect();
        let moved = |key: &OsStr| -> Option<OsString> {
            let key = Path::new(key);
            let old = key.ancestors().find(|a| to.contains_key(*a))?;
            let below = key.strip_prefix(old).ok()?;
            let new = &to[old];
            Some(match below.as_os_str().is_empty() {
                true => new.clone().into_os_string(),
                false => new.join(below).into_os_string(),
            })
        };
        for e in self.entries.iter_mut().chain(self.all.iter_mut()) {
            if let Some(new) = moved(&e.os_name) {
                let name = Path::new(&new).file_name().unwrap_or(&new);
                e.name = name.to_string_lossy().into_owned();
                e.os_name = new;
            }
        }
        self.selected = std::mem::take(&mut self.selected)
            .into_iter()
            .map(|k| moved(&k).unwrap_or(k))
            .collect();
    }

    /// The paths (below `cwd`) of the files of a list, the whole list even
    /// while a filter hides some.
    pub fn list_rels(&self) -> Vec<OsString> {
        let all = if self.all.is_empty() {
            &self.entries
        } else {
            &self.all
        };
        all.iter()
            .filter(|e| e.kind != EntryKind::Parent)
            .map(|e| e.os_name.clone())
            .collect()
    }

    /// The listing source of a list panel: its own files, looked at again.
    pub fn list_vfs(&self) -> crate::feed::ListVfs {
        crate::feed::ListVfs {
            // the folder that was searched, whatever `cwd` says
            root: match &self.location {
                Location::List(s) => s.root.clone(),
                _ => self.cwd.clone(),
            },
            rels: self.list_rels(),
        }
    }

    /// Register a pending load; a newer request supersedes any older one.
    pub fn begin_change_dir(
        &mut self,
        id: u64,
        dir: PathBuf,
        focus: Option<OsString>,
        kind: LoadKind,
    ) -> LoadRequest {
        // a folder outside the archive file is read from the disk
        let location = match &self.location {
            Location::Archive(s) if !dir.starts_with(&s.path) => Some(Location::Local),
            // any move but a re-read of the list itself leaves the list
            Location::List(_) if kind != LoadKind::Reload => Some(Location::Local),
            _ => None,
        };
        self.begin_change_dir_in(id, dir, focus, kind, location)
    }

    /// [`Panel::begin_change_dir`] reading `dir` from `location` (None: here).
    pub fn begin_change_dir_in(
        &mut self,
        id: u64,
        dir: PathBuf,
        focus: Option<OsString>,
        kind: LoadKind,
        location: Option<Location>,
    ) -> LoadRequest {
        // a folder read from the disk is spelled so that Win32 reads that very
        // folder (`foo.` is not `foo`); archive and remote paths stay as they are
        let local = match &location {
            Some(l) => matches!(l, Location::Local),
            None => matches!(self.location, Location::Local),
        };
        let dir = if local {
            crate::platform::exact(&dir)
        } else {
            dir
        };
        let req = LoadRequest {
            id,
            dir,
            focus,
            kind,
            location,
            quiet: false,
        };
        if let Some(removed) = self.removed.as_mut() {
            removed.load.get_or_insert(id);
        }
        self.loading = Some(req.clone());
        req
    }

    /// Open the archive file `path` in this panel (the panel shows the
    /// archive once the load lands).
    pub fn begin_open_archive(
        &mut self,
        id: u64,
        path: PathBuf,
        kind: crate::archive::Kind,
    ) -> LoadRequest {
        let session = Arc::new(crate::archive_io::ArchiveSession::new(path.clone(), kind));
        self.begin_change_dir_in(
            id,
            path,
            None,
            LoadKind::Enter,
            Some(Location::Archive(session)),
        )
    }

    /// The real folder this panel is in: the one holding the archive file
    /// while inside an archive.
    pub fn real_cwd(&self) -> PathBuf {
        match &self.location {
            Location::Archive(s) => s
                .path
                .parent()
                .map_or_else(|| self.cwd.clone(), Path::to_path_buf),
            _ => self.cwd.clone(),
        }
    }

    /// Async counterpart of `go_parent`; None at the filesystem root.
    pub fn begin_parent(&mut self, id: u64) -> Option<LoadRequest> {
        if let Location::List(s) = &self.location {
            // back to the searched folder, the cursor where it was
            let focus = s.back_focus.clone();
            let dir = self.cwd.clone();
            return Some(self.begin_change_dir(id, dir, focus, LoadKind::Parent));
        }
        let parent = self.cwd.parent().map(Path::to_path_buf)?;
        let from = self.cwd.file_name().map(OsStr::to_os_string);
        Some(self.begin_change_dir(id, parent, from, LoadKind::Parent))
    }

    /// Async counterpart of `reload`. `focus` None keeps the cursor on the
    /// entry under it when the load finishes.
    pub fn begin_reload(&mut self, id: u64, focus: Option<OsString>) -> LoadRequest {
        let dir = self.cwd.clone();
        self.reload_after_load = false;
        self.begin_change_dir(id, dir, focus, LoadKind::Reload)
    }

    /// A reload the folder watcher asks for: like [`Panel::begin_reload`],
    /// but it shows no "loading" and leaves the preview alone.
    pub fn begin_auto_reload(&mut self, id: u64) -> LoadRequest {
        let mut req = self.begin_reload(id, None);
        req.quiet = true;
        self.loading = Some(req.clone());
        req
    }

    /// The pending load again under a new id (its connection was made anew):
    /// what the old one answers is dropped.
    pub fn begin_again(&mut self, id: u64) -> Option<LoadRequest> {
        let req = self.loading.as_mut()?;
        req.id = id;
        let req = req.clone();
        // as any other request: a removal seen meanwhile waits for this one
        if let Some(removed) = self.removed.as_mut() {
            removed.load.get_or_insert(id);
        }
        Some(req)
    }

    /// A load the user should see (the title and status say "Loading…").
    pub fn loading_visible(&self) -> bool {
        self.loading.as_ref().is_some_and(|r| !r.quiet)
    }

    pub fn begin_toggle_hidden(&mut self, id: u64) -> LoadRequest {
        self.show_hidden = !self.show_hidden;
        self.begin_reload(id, None)
    }

    /// Async counterpart of `enter`.
    pub fn begin_enter(&mut self, id: u64) -> AsyncEnter {
        let Some(entry) = self.current() else {
            return AsyncEnter::Nothing;
        };
        match entry.kind {
            EntryKind::Parent => match self.begin_parent(id) {
                Some(req) => AsyncEnter::Load(req),
                None => AsyncEnter::Nothing,
            },
            EntryKind::Dir
            | EntryKind::Symlink {
                target_is_dir: true,
            } => {
                let dir = self.path_of(&entry.os_name);
                AsyncEnter::Load(self.begin_change_dir(id, dir, None, LoadKind::Enter))
            }
            _ => AsyncEnter::Opened(self.path_of(&entry.os_name)),
        }
    }

    /// The disk space of `dir`, when this panel still shows that local
    /// folder; true when it was taken.
    pub fn set_space(&mut self, id: u64, dir: &Path, space: Option<(u64, u64)>) -> bool {
        if !matches!(self.location, Location::Local)
            || self.shown_load != Some(id)
            || self.cwd != dir
            || self.space == space
        {
            return false;
        }
        self.space = space;
        true
    }

    /// Apply a finished load. Returns false (and changes nothing) when the
    /// result does not belong to the pending request.
    pub fn finish_load(&mut self, res: LoadResult) -> bool {
        if self.loading.as_ref().map(|r| r.id) != Some(res.id) {
            return false;
        }
        let Some(req) = self.loading.take() else {
            return false;
        };
        let sorted = res.sorted;
        let listing = match res.result {
            Ok(l) => {
                // another folder may be on another disk: no figure until its
                // own arrives ([`Panel::set_space`]); a reload keeps it
                if res.dir != self.cwd {
                    self.space = None;
                }
                self.shown_load = Some(res.id);
                let since = self.removed.as_ref().and_then(|r| r.load);
                if since.is_some_and(|first| res.id >= first) {
                    self.removed = None;
                }
                l
            }
            Err(msg) => {
                if self.listing_is_empty() {
                    self.set_listing(parent_only(&self.cwd));
                }
                self.error = Some(msg);
                return true;
            }
        };
        match req.kind {
            LoadKind::Enter | LoadKind::Parent => {
                if let Some(location) = req.location {
                    self.location = location;
                }
                self.cwd = req.dir;
                self.cursor = 0;
                self.scroll = 0;
                self.selected.clear();
                self.drop_filter();
                self.apply_listing_sorted(listing, sorted);
                self.focus_missed = None;
                if let Some(n) = req.focus {
                    match self.entries.iter().position(|e| e.os_name == n) {
                        Some(i) => self.cursor = i,
                        None if req.kind == LoadKind::Enter => self.focus_missed = Some(n),
                        None => {}
                    }
                }
            }
            LoadKind::Reload => {
                self.keeping_cursor(req.focus, |p| p.apply_listing_sorted(listing, sorted));
            }
        }
        true
    }

    /// Go to the parent directory, focusing the directory we came from.
    /// Returns false at the filesystem root or when the parent can't be read.
    pub fn go_parent(&mut self) -> bool {
        let Some(parent) = self.cwd.parent().map(Path::to_path_buf) else {
            return false;
        };
        let from = self.cwd.file_name().map(OsStr::to_os_string);
        self.change_dir(parent, from.as_deref())
    }

    pub fn enter(&mut self) -> EnterResult {
        let Some(entry) = self.current() else {
            return EnterResult::Nothing;
        };
        match entry.kind {
            EntryKind::Parent => {
                if self.go_parent() {
                    EnterResult::Entered
                } else {
                    EnterResult::Nothing
                }
            }
            EntryKind::Dir
            | EntryKind::Symlink {
                target_is_dir: true,
            } => {
                let dir = self.path_of(&entry.os_name);
                if self.change_dir(dir, None) {
                    EnterResult::Entered
                } else {
                    EnterResult::Nothing
                }
            }
            _ => EnterResult::Opened(self.path_of(&entry.os_name)),
        }
    }
}

fn parent_entry() -> Entry {
    Entry {
        name: "..".to_string(),
        os_name: "..".into(),
        kind: EntryKind::Parent,
        size: 0,
        modified: None,
        mode: 0,
        hidden: false,
        extra: Default::default(),
    }
}

#[cfg(unix)]
fn mode_of(meta: &fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    meta.mode() & 0o7777
}

/// Windows has only the readonly attribute: report 0o444 if readonly, else 0o666.
#[cfg(windows)]
fn mode_of(meta: &fs::Metadata) -> u32 {
    if meta.permissions().readonly() {
        0o444
    } else {
        0o666
    }
}

#[cfg(not(any(unix, windows)))]
fn mode_of(_meta: &fs::Metadata) -> u32 {
    0
}

/// The column metadata of a local entry. Runs on the loader worker, with the
/// `lstat` already in hand: only a symlink costs one more `readlink`.
fn extra_of(path: &Path, meta: &fs::Metadata) -> Extra {
    let link = meta
        .file_type()
        .is_symlink()
        .then(|| fs::read_link(path).ok())
        .flatten()
        .map(|t| t.to_string_lossy().into());
    Extra {
        link,
        uid: uid_of(meta),
        owner: None,
        no_mode: false,
        no_size: false,
        attrs: attrs_of(meta),
    }
}

#[cfg(unix)]
fn uid_of(meta: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.uid())
}

#[cfg(not(unix))]
fn uid_of(_meta: &fs::Metadata) -> Option<u32> {
    None
}

#[cfg(windows)]
fn attrs_of(meta: &fs::Metadata) -> u32 {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes()
}

#[cfg(not(windows))]
fn attrs_of(_meta: &fs::Metadata) -> u32 {
    0
}

/// One user-name lookup: found, certainly no such user, or an error that
/// may pass (EINTR, a slow directory service).
#[cfg(unix)]
enum Lookup {
    Found(String),
    NotFound,
    Failed,
}

/// The name for `uid` through `cache`: names and "no such user" are kept,
/// errors are not, so a later call asks again.
#[cfg(unix)]
fn owner_cached(
    cache: &std::sync::Mutex<std::collections::HashMap<u32, std::sync::Arc<str>>>,
    uid: u32,
    lookup: &dyn Fn(u32) -> Lookup,
) -> crate::owner::Found {
    use std::sync::Arc;
    if let Some(name) = cache.lock().ok().and_then(|c| c.get(&uid).cloned()) {
        return crate::owner::Found { name, sure: true };
    }
    let (name, sure): (Arc<str>, bool) = match lookup(uid) {
        Lookup::Found(n) => (n.into(), true),
        Lookup::NotFound => (uid.to_string().into(), true),
        Lookup::Failed => (uid.to_string().into(), false),
    };
    if sure && let Ok(mut c) = cache.lock() {
        c.insert(uid, Arc::clone(&name));
    }
    crate::owner::Found { name, sure }
}

/// The user name of `uid` (the number when it has none), looked up once per
/// process. Blocking: never on the UI thread, and a listing does not wait for
/// it either ([`crate::owner::OwnerNames`]).
#[cfg(unix)]
pub fn owner_lookup(uid: u32) -> crate::owner::Found {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<u32, Arc<str>>>> = OnceLock::new();
    owner_cached(CACHE.get_or_init(Default::default), uid, &user_lookup)
}

#[cfg(not(unix))]
pub fn owner_lookup(uid: u32) -> crate::owner::Found {
    crate::owner::Found {
        name: uid.to_string().into(),
        sure: true,
    }
}

/// The name [`owner_lookup`] finds.
pub fn owner_for(uid: u32) -> std::sync::Arc<str> {
    owner_lookup(uid).name
}

/// A non-zero `getpwuid_r` result: some systems and NSS backends report an
/// unknown user this way instead of a null result.
#[cfg(unix)]
fn failed_lookup(rc: i32) -> Lookup {
    match rc {
        libc::ENOENT | libc::ESRCH | libc::EBADF | libc::EPERM => Lookup::NotFound,
        _ => Lookup::Failed,
    }
}

#[cfg(unix)]
fn user_lookup(uid: u32) -> Lookup {
    use std::ffi::CStr;
    let mut buf = vec![0u8; 1024];
    let mut tries = 0;
    loop {
        // SAFETY: `pwd` and `buf` outlive the call; `getpwuid_r` only writes
        // inside them, and `pw_name` points into `buf` when `found` is set.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                uid as libc::uid_t,
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut found,
            )
        };
        tries += 1;
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        if rc == libc::EINTR && tries < 8 {
            continue;
        }
        if rc != 0 {
            return failed_lookup(rc);
        }
        if found.is_null() || pwd.pw_name.is_null() {
            return Lookup::NotFound;
        }
        // SAFETY: non-null, NUL-terminated inside `buf`.
        let name = unsafe { CStr::from_ptr(pwd.pw_name) };
        return Lookup::Found(name.to_string_lossy().into_owned());
    }
}

/// Hidden by the platform: a leading dot everywhere, plus the hidden attribute on Windows.
pub(crate) fn is_hidden(name: &str, meta: &fs::Metadata) -> bool {
    name.starts_with('.') || hidden_attr(meta)
}

#[cfg(windows)]
fn hidden_attr(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
fn hidden_attr(_meta: &fs::Metadata) -> bool {
    false
}

fn parent_only(cwd: &Path) -> Vec<Entry> {
    cwd.parent().map(|_| parent_entry()).into_iter().collect()
}

/// What reading a folder gave.
#[derive(Debug, Clone)]
pub struct Listed {
    /// `..` first.
    pub entries: Vec<Entry>,
    /// How many items are left out because of an error.
    pub skipped: usize,
    /// Is there a file for the `.env` window (shown here or not)? `None`:
    /// not looked for, as on a server.
    pub env_file: Option<bool>,
}

impl Listed {
    pub fn new(entries: Vec<Entry>, skipped: usize) -> Self {
        Listed {
            entries,
            skipped,
            env_file: None,
        }
    }
}

/// The folder `cwd` of this computer, or an error message when it is
/// unreadable.
pub fn read_listing(cwd: &Path, show_hidden: bool) -> Result<Listed, String> {
    let at = crate::platform::exact(cwd);
    let rd = fs::read_dir(&at).map_err(|e| format!("{}: {}", crate::platform::shown(cwd), e))?;
    let names = rd.map(|r| r.map(|de| de.file_name()));
    Ok(build_listing(&at, names, show_hidden))
}

/// Build the sorted listing from directory item names; items that errored
/// (iteration or metadata) are counted, not shown.
fn build_listing(
    cwd: &Path,
    names: impl Iterator<Item = io::Result<OsString>>,
    show_hidden: bool,
) -> Listed {
    build_listing_with(cwd, names, show_hidden, &|p| fs::symlink_metadata(p))
}

/// [`build_listing`] with an injectable `lstat`.
fn build_listing_with(
    cwd: &Path,
    names: impl Iterator<Item = io::Result<OsString>>,
    show_hidden: bool,
    stat: &dyn Fn(&Path) -> io::Result<fs::Metadata>,
) -> Listed {
    let mut skipped = 0;
    let mut env_file = false;
    let mut items: Vec<Entry> = Vec::new();
    for r in names {
        let Ok(os_name) = r else {
            skipped += 1;
            continue;
        };
        let name = os_name.to_string_lossy().into_owned();
        env_file = env_file || crate::env_guard::is_env_file(cwd, &os_name);
        // Dot-prefixed names are hidden everywhere: skip them before any stat.
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let path = crate::platform::join_exact(cwd, &os_name);
        let Ok(meta) = stat(&path) else {
            // Hidden entries stay out of the error count when hidden are not shown.
            if !name.starts_with('.') || show_hidden {
                skipped += 1;
            }
            continue;
        };
        let hidden = is_hidden(&name, &meta);
        if hidden && !show_hidden {
            continue;
        }
        items.push(entry_from_meta(&path, name, os_name, &meta, hidden));
    }

    Listed {
        entries: finish_listing(cwd, items),
        skipped,
        env_file: Some(env_file),
    }
}

/// The entry for `path`, whose `lstat` is `meta`.
pub(crate) fn entry_from_meta(
    path: &Path,
    name: String,
    os_name: OsString,
    meta: &fs::Metadata,
    hidden: bool,
) -> Entry {
    let kind = if meta.file_type().is_symlink() {
        let target_is_dir = fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false);
        EntryKind::Symlink { target_is_dir }
    } else if meta.is_dir() {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    Entry {
        name,
        os_name,
        kind,
        size: meta.len(),
        modified: meta.modified().ok(),
        mode: mode_of(meta),
        hidden,
        extra: extra_of(path, meta),
    }
}

/// Sort entries (dirs first, then case-insensitive by name) and put `..`
/// first unless `cwd` is a root.
pub(crate) fn finish_listing(cwd: &Path, mut items: Vec<Entry>) -> Vec<Entry> {
    let is_dirlike = |e: &Entry| {
        matches!(
            e.kind,
            EntryKind::Dir
                | EntryKind::Symlink {
                    target_is_dir: true
                }
        )
    };
    items.sort_by(|a, b| {
        is_dirlike(b)
            .cmp(&is_dirlike(a))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.os_name.cmp(&b.os_name))
    });

    let mut out = parent_only(cwd);
    out.extend(items);
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn set_location_resets_listing_state() {
        use crate::remote::{RemoteOs, ScpMode, SshTarget};
        use crate::session::{RemoteSession, SystemCmd};
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "x").unwrap();
        let mut p = Panel::new(t.path());
        p.selected.insert("a".into());
        p.cursor = 1;
        p.error = Some("x".into());
        p.begin_reload(1, None);
        p.space = Some((1, 2));
        p.shown_load = Some(7);
        let s = std::sync::Arc::new(RemoteSession::new(
            "web".into(),
            SshTarget {
                host: "h".into(),
                port: None,
                control_path: "/tmp/x".into(),
            },
            RemoteOs::Linux,
            ScpMode::Sftp,
            std::sync::Arc::new(SystemCmd),
        ));
        p.set_location(Location::Remote(s), PathBuf::from("/srv"));
        assert!(p.location.is_remote());
        assert_eq!(p.cwd, PathBuf::from("/srv"));
        assert!(p.entries.is_empty() && p.selected.is_empty());
        assert!(p.error.is_none() && p.loading.is_none());
        assert_eq!((p.cursor, p.scroll), (0, 0));
        // back to a local folder, maybe on another disk
        p.space = Some((1, 2));
        p.shown_load = Some(7);
        p.set_location(Location::Local, t.path().to_path_buf());
        assert_eq!(p.space, None, "the old disk's figure is gone");
        assert!(!p.set_space(7, t.path(), Some((3, 4))), "a late answer");
    }

    use super::*;
    use std::fs;

    fn names(p: &Panel) -> Vec<&str> {
        p.entries.iter().map(|e| e.name.as_str()).collect()
    }

    #[test]
    fn dirs_before_files_case_insensitive_parent_first() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("b.txt"), "x").unwrap();
        fs::write(t.path().join("A.txt"), "x").unwrap();
        fs::create_dir(t.path().join("zdir")).unwrap();
        fs::create_dir(t.path().join("Adir")).unwrap();
        let p = Panel::new(t.path());
        assert_eq!(names(&p), vec!["..", "Adir", "zdir", "A.txt", "b.txt"]);
        assert_eq!(p.entries[0].kind, EntryKind::Parent);
        assert_eq!(p.entries[1].kind, EntryKind::Dir);
        assert_eq!(p.entries[3].kind, EntryKind::File);
        assert_eq!(p.entries[3].size, 1);
        assert!(p.error.is_none());
    }

    #[test]
    fn no_parent_at_root() {
        assert!(parent_only(Path::new("/")).is_empty());
        assert_eq!(parent_only(Path::new("/tmp")).len(), 1);
    }

    #[test]
    fn enter_vanished_dir_fails_and_keeps_location() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("gone")).unwrap();
        let mut p = Panel::new(t.path());
        let cwd = p.cwd.clone();
        p.cursor = 1;
        fs::remove_dir(t.path().join("gone")).unwrap();
        assert_eq!(p.enter(), EnterResult::Nothing);
        assert_eq!(p.cwd, cwd);
        assert!(p.error.is_some());
    }

    #[test]
    fn reload_failure_keeps_entries_and_selection() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("d");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("a"), "").unwrap();
        let mut p = Panel::new(&dir);
        p.selected.insert("a".into());
        fs::remove_file(dir.join("a")).unwrap();
        fs::remove_dir(&dir).unwrap();
        p.reload();
        assert!(p.error.is_some());
        assert_eq!(names(&p), vec!["..", "a"]);
        assert!(p.selected.contains(OsStr::new("a")));
    }

    #[test]
    fn hidden_omitted_then_shown_cursor_preserved() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join(".hid"), "").unwrap();
        fs::write(t.path().join("vis"), "").unwrap();
        let mut p = Panel::new(t.path());
        assert_eq!(names(&p), vec!["..", "vis"]);
        p.cursor = 1;
        p.toggle_hidden();
        assert!(p.show_hidden);
        assert_eq!(names(&p), vec!["..", ".hid", "vis"]);
        assert!(p.entries[1].hidden);
        assert_eq!(p.current().unwrap().name, "vis");
        assert_eq!(p.cursor, 2);
        p.toggle_hidden();
        assert_eq!(p.current().unwrap().name, "vis");
    }

    #[cfg(windows)]
    #[test]
    fn a_local_listing_carries_windows_attributes() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("ro.txt");
        fs::write(&f, "x").unwrap();
        let original = fs::metadata(&f).unwrap().permissions();
        let mut perm = original.clone();
        perm.set_readonly(true);
        fs::set_permissions(&f, perm).unwrap();
        let entries = read_listing(t.path(), true).unwrap().entries;
        let e = entries.iter().find(|e| e.name == "ro.txt").unwrap();
        assert_ne!(e.extra.attrs & 0x1, 0, "read-only bit");
        assert!(crate::classic::perm_text(e).starts_with('R'));
        assert!(e.extra.owner.is_none());
        // put the original permissions back (never `set_readonly(false)`)
        fs::set_permissions(&f, original).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn owner_lookup_caches_found_and_not_found_but_never_errors() {
        use std::cell::Cell;
        use std::collections::HashMap;
        use std::sync::Mutex;
        let cache = Mutex::new(HashMap::new());
        let n = &Cell::new(0);
        let look = |r: fn() -> Lookup| {
            n.set(0);
            move |_: u32| {
                n.set(n.get() + 1);
                r()
            }
        };
        let f = look(|| Lookup::Found("bob".into()));
        assert_eq!(&*owner_cached(&cache, 1, &f).name, "bob");
        assert_eq!(&*owner_cached(&cache, 1, &f).name, "bob");
        assert_eq!(n.get(), 1, "found is cached");
        let f = look(|| Lookup::NotFound);
        assert_eq!(&*owner_cached(&cache, 2, &f).name, "2");
        assert_eq!(&*owner_cached(&cache, 2, &f).name, "2");
        assert_eq!(n.get(), 1, "not found is cached");
        let f = look(|| Lookup::Failed);
        assert_eq!(&*owner_cached(&cache, 3, &f).name, "3");
        assert_eq!(&*owner_cached(&cache, 3, &f).name, "3");
        assert_eq!(n.get(), 2, "an error is retried next time");
        assert!(!owner_cached(&cache, 3, &f).sure);
    }

    #[cfg(unix)]
    #[test]
    fn some_errno_values_mean_no_such_user() {
        for rc in [libc::ENOENT, libc::ESRCH, libc::EBADF, libc::EPERM] {
            assert!(matches!(failed_lookup(rc), Lookup::NotFound), "{rc}");
        }
        for rc in [libc::EIO, libc::EMFILE, libc::ENOMEM] {
            assert!(matches!(failed_lookup(rc), Lookup::Failed), "{rc}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_real_lookup_names_the_current_owner_and_numbers_unknown_ids() {
        use std::os::unix::fs::MetadataExt;
        let me = fs::metadata(".").unwrap().uid();
        assert!(!owner_for(me).is_empty());
        assert!(std::sync::Arc::ptr_eq(&owner_for(me), &owner_for(me)));
        assert_eq!(&*owner_for(4_000_000_123), "4000000123");
    }

    #[cfg(unix)]
    #[test]
    fn symlink_kinds() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("f"), "").unwrap();
        symlink(t.path().join("d"), t.path().join("ld")).unwrap();
        symlink(t.path().join("f"), t.path().join("lf")).unwrap();
        symlink(t.path().join("nope"), t.path().join("lb")).unwrap();
        let p = Panel::new(t.path());
        let kind = |n: &str| p.entries.iter().find(|e| e.name == n).unwrap().kind.clone();
        assert_eq!(
            kind("ld"),
            EntryKind::Symlink {
                target_is_dir: true
            }
        );
        assert_eq!(
            kind("lf"),
            EntryKind::Symlink {
                target_is_dir: false
            }
        );
        assert_eq!(
            kind("lb"),
            EntryKind::Symlink {
                target_is_dir: false
            }
        );
        // symlink-to-dir sorts with directories
        assert_eq!(names(&p), vec!["..", "d", "ld", "f", "lb", "lf"]);
    }

    #[test]
    fn korean_and_space_names() {
        let t = tempfile::tempdir().unwrap();
        for n in ["나무 파일.txt", "가방.txt", "다람쥐.txt", "my file.txt"] {
            fs::write(t.path().join(n), "").unwrap();
        }
        fs::create_dir(t.path().join("한 글")).unwrap();
        let p = Panel::new(t.path());
        assert_eq!(
            names(&p),
            vec![
                "..",
                "한 글",
                "my file.txt",
                "가방.txt",
                "나무 파일.txt",
                "다람쥐.txt"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn permission_denied_sets_error() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("locked");
        fs::create_dir(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o000)).unwrap();
        let p = Panel::new(&d);
        let readable = fs::read_dir(&d).is_ok(); // root can read
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            let err = p.error.as_ref().expect("error set");
            assert!(err.contains("ermission denied"), "{err}");
            assert!(err.contains("locked"), "{err}");
            assert_eq!(names(&p), vec![".."]);
        }
    }

    #[test]
    fn reload_keeps_cursor_on_name() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("b"), "").unwrap();
        fs::write(t.path().join("c"), "").unwrap();
        let mut p = Panel::new(t.path());
        p.cursor = 2; // c
        fs::write(t.path().join("a"), "").unwrap();
        p.reload();
        assert_eq!(p.current().unwrap().name, "c");
        assert_eq!(p.cursor, 3);
    }

    #[test]
    fn reload_clamps_when_cursor_entry_deleted() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "").unwrap();
        fs::write(t.path().join("b"), "").unwrap();
        let mut p = Panel::new(t.path());
        p.cursor = 2; // b, last
        fs::remove_file(t.path().join("b")).unwrap();
        p.reload();
        assert_eq!(p.cursor, 1);
        assert_eq!(p.current().unwrap().name, "a");
    }

    fn gone(t: &tempfile::TempDir, range: std::ops::Range<usize>) {
        for i in range {
            fs::remove_file(t.path().join(format!("f{i:02}"))).unwrap();
        }
    }

    /// f01..f40, f15..f19 selected, the cursor on f18, drawn 10 rows high.
    fn forty() -> (tempfile::TempDir, Panel) {
        let t = tempfile::tempdir().unwrap();
        for i in 1..41 {
            fs::write(t.path().join(format!("f{i:02}")), "").unwrap();
        }
        let mut p = Panel::new(t.path());
        for i in 15..20 {
            p.selected.insert(format!("f{i}").into());
        }
        p.cursor = 18; // `..` is row 0
        p.scroll = 12;
        (t, p)
    }

    #[test]
    fn reload_after_a_delete_around_the_cursor_goes_to_the_next_entry() {
        let (t, mut p) = forty();
        gone(&t, 15..20);
        p.reload();
        assert_eq!(p.current().unwrap().name, "f20");
        assert_eq!(p.cursor - p.scroll, 6, "the same row on screen");
        assert!(p.selected.is_empty());
    }

    #[test]
    fn a_background_reload_after_a_delete_goes_to_the_next_entry() {
        let (t, mut p) = forty();
        let req = p.begin_reload(1, None);
        gone(&t, 15..20);
        fs::write(t.path().join("a-new"), "").unwrap();
        assert!(p.finish_load(load_of(&req, false)));
        assert_eq!(p.current().unwrap().name, "f20");
        assert_eq!(p.cursor - p.scroll, 6);
    }

    #[test]
    fn the_end_of_a_shorter_list_shows_no_empty_rows() {
        let (t, mut p) = forty();
        p.cursor = 40;
        p.scroll = 31;
        gone(&t, 36..41);
        p.reload();
        p.ensure_visible(10);
        assert_eq!(p.current().unwrap().name, "f35");
        assert_eq!(p.scroll, p.entries.len() - 10);
    }

    #[test]
    fn a_filtered_list_follows_the_same_rule() {
        let (t, mut p) = forty();
        p.set_filter("f1");
        p.cursor = p.entries.iter().position(|e| e.name == "f14").unwrap();
        gone(&t, 13..16);
        p.reload();
        assert_eq!(p.current().unwrap().name, "f16");
    }

    #[test]
    fn a_list_sorted_by_date_goes_to_the_next_in_that_order() {
        let t = tempfile::tempdir().unwrap();
        // newest first: d, c, b, a
        for (i, n) in ["a", "b", "c", "d"].iter().enumerate() {
            let f = fs::File::create(t.path().join(n)).unwrap();
            let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1000 + i as u64);
            f.set_modified(at).unwrap();
        }
        let mut p = Panel::new(t.path());
        p.set_sort(Sort {
            key: SortKey::Time,
            reverse: false,
        });
        assert_eq!(names(&p), ["..", "d", "c", "b", "a"]);
        p.cursor = 2; // c
        fs::remove_file(t.path().join("c")).unwrap();
        p.reload();
        assert_eq!(p.current().unwrap().name, "b");
    }

    #[test]
    fn a_reload_asking_for_a_new_entry_leaves_the_scroll() {
        let (t, mut p) = forty();
        let req = p.begin_reload(1, Some("f15-new".into()));
        fs::write(t.path().join("f15-new"), "").unwrap();
        assert!(p.finish_load(load_of(&req, false)));
        assert_eq!(p.current().unwrap().name, "f15-new");
        assert_eq!((p.cursor, p.scroll), (16, 12));
    }

    #[test]
    fn only_a_reload_started_after_the_job_shows_the_folder_is_still_there() {
        let (_t, mut p) = forty();
        let gone = [p.cwd.clone()];
        let before = p.begin_reload(1, None);
        p.watch_removed(&gone);
        assert!(p.finish_load(load_of(&before, false)));
        assert!(p.removed.is_some());
        let after = p.begin_reload(2, None);
        assert!(p.finish_load(load_of(&after, false)));
        assert!(p.removed.is_none());
    }

    #[test]
    fn the_same_folder_deleted_by_several_jobs_is_kept_once() {
        let (_t, mut p) = forty();
        let gone = [p.cwd.clone(), p.cwd.parent().unwrap().to_path_buf()];
        for _ in 0..3 {
            p.watch_removed(&gone);
        }
        assert_eq!(p.removed.as_ref().unwrap().paths, gone);
    }

    /// Checked against sorting the vanished entry into the listing.
    #[test]
    fn the_place_of_a_vanished_entry_is_found_without_going_through_the_listing() {
        let entry = |name: &str, file: bool, size: u64| Entry {
            name: name.into(),
            os_name: name.into(),
            size,
            kind: if file {
                EntryKind::File
            } else {
                EntryKind::Dir
            },
            ..parent_entry()
        };
        let folders = ["Beta", "a", "b.d", "가 나", "z"];
        let files = [
            "A.txt", "a.rs", "b", "c.TXT", "d'.rs", ".x", "하.txt", "zz.zip",
        ];
        let t = tempfile::tempdir().unwrap();
        let mut p = Panel::new(t.path());
        let before = crate::keep::neighbour_searches();
        let mut wanted = Vec::new();
        let mut got = Vec::new();
        for key in [SortKey::Name, SortKey::Ext, SortKey::Size] {
            for reverse in [false, true] {
                let sort = Sort { key, reverse };
                let mut all = vec![parent_entry()];
                all.extend(folders.iter().map(|n| entry(n, false, 0)));
                all.extend(
                    files
                        .iter()
                        .enumerate()
                        .map(|(i, n)| entry(n, true, i as u64 % 3)),
                );
                sort_entries(&mut all, sort);
                p.sort = sort;
                for at in 1..all.len() {
                    let file = all[at].kind == EntryKind::File;
                    if file && key == SortKey::Size {
                        continue;
                    }
                    let mut left = all.clone();
                    let gone = left.remove(at);
                    let next = left.get(at).unwrap_or(&left[at - 1]).name.clone();
                    p.entries = left;
                    p.cursor_where(&Vanished {
                        name: gone.os_name,
                        file,
                    });
                    wanted.push((sort, gone.name.clone(), next));
                    got.push((sort, gone.name, p.current().unwrap().name.clone()));
                }
            }
        }
        assert_eq!(got, wanted);
        assert_eq!(crate::keep::neighbour_searches(), before);
    }

    #[test]
    fn where_the_order_cannot_tell_the_cursor_goes_to_the_row_of_the_parent() {
        let (_t, mut p) = forty();
        let gone = |file| Vanished {
            name: "f20".into(),
            file,
        };
        for (key, file) in [
            (SortKey::Time, false),
            (SortKey::Time, true),
            (SortKey::Size, true),
        ] {
            p.set_sort(Sort {
                key,
                reverse: false,
            });
            p.cursor = 7;
            p.cursor_where(&gone(file));
            assert_eq!(p.current().unwrap().name, "..", "{key:?}");
        }
        // only `..` left
        p.set_sort(Sort::default());
        p.entries.truncate(1);
        p.cursor_where(&gone(false));
        assert_eq!(p.cursor, 0);
        p.entries.clear();
        p.cursor_where(&gone(false));
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn a_reload_that_keeps_the_cursor_entry_builds_nothing_for_the_neighbour_rule() {
        let t = tempfile::tempdir().unwrap();
        let mut p = Panel::new(t.path());
        let listing: Vec<Entry> = (0..100_000)
            .map(|i| Entry {
                name: format!("f{i:06}"),
                os_name: format!("f{i:06}").into(),
                kind: EntryKind::File,
                ..parent_entry()
            })
            .collect();
        p.keeping_cursor(None, |p| p.set_listing(listing.clone()));
        p.cursor = 50_000;
        let before = crate::keep::neighbour_searches();
        p.keeping_cursor(None, |p| p.set_listing(listing.clone()));
        assert_eq!(p.cursor, 50_000);
        assert_eq!(crate::keep::neighbour_searches(), before);
    }

    fn mk(n: usize) -> (tempfile::TempDir, Panel) {
        let t = tempfile::tempdir().unwrap();
        for i in 0..n {
            fs::write(t.path().join(format!("f{i:02}")), "").unwrap();
        }
        let p = Panel::new(t.path());
        (t, p)
    }

    #[test]
    fn move_up_down_clamp() {
        let (_t, mut p) = mk(2); // "..", f00, f01
        p.move_up();
        assert_eq!(p.cursor, 0);
        p.move_down();
        p.move_down();
        p.move_down();
        assert_eq!(p.cursor, 2);
    }

    #[test]
    fn page_home_end_clamp() {
        let (_t, mut p) = mk(9); // 10 entries
        p.page_down(4);
        assert_eq!(p.cursor, 4);
        p.page_down(100);
        assert_eq!(p.cursor, 9);
        p.page_up(4);
        assert_eq!(p.cursor, 5);
        p.page_up(100);
        assert_eq!(p.cursor, 0);
        p.end();
        assert_eq!(p.cursor, 9);
        p.home();
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn navigation_on_empty_panel_is_noop() {
        let mut p = Panel::new("/");
        p.entries.clear();
        p.cursor = 0;
        p.move_up();
        p.move_down();
        p.page_up(5);
        p.page_down(5);
        p.home();
        p.end();
        assert_eq!(p.cursor, 0);
    }

    #[test]
    fn enter_dir_changes_cwd_and_resets() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("sub")).unwrap();
        fs::write(t.path().join("sub/x"), "").unwrap();
        let mut p = Panel::new(t.path());
        p.cursor = 1;
        p.selected.insert("sub".into());
        assert_eq!(p.enter(), EnterResult::Entered);
        assert!(p.cwd.ends_with("sub"));
        assert_eq!(p.cursor, 0);
        assert!(p.selected.is_empty());
        assert_eq!(names(&p), vec!["..", "x"]);
    }

    #[test]
    fn enter_file_opens_without_state_change() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a.txt"), "").unwrap();
        let mut p = Panel::new(t.path());
        let cwd = p.cwd.clone();
        p.cursor = 1;
        assert_eq!(p.enter(), EnterResult::Opened(cwd.join("a.txt")));
        assert_eq!(p.cwd, cwd);
        assert_eq!(p.cursor, 1);
    }

    #[cfg(unix)]
    #[test]
    fn enter_symlink_dir_and_file() {
        use std::os::unix::fs::symlink;
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        fs::write(t.path().join("f"), "").unwrap();
        symlink(t.path().join("d"), t.path().join("ld")).unwrap();
        symlink(t.path().join("f"), t.path().join("lf")).unwrap();
        let mut p = Panel::new(t.path());
        let cwd = p.cwd.clone();
        p.cursor = p.entries.iter().position(|e| e.name == "lf").unwrap();
        assert_eq!(p.enter(), EnterResult::Opened(cwd.join("lf")));
        p.cursor = p.entries.iter().position(|e| e.name == "ld").unwrap();
        assert_eq!(p.enter(), EnterResult::Entered);
        assert_eq!(p.cwd, cwd.join("ld"));
    }

    #[test]
    fn enter_parent_entry_goes_up() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("sub")).unwrap();
        let mut p = Panel::new(t.path().join("sub"));
        assert_eq!(p.current().unwrap().kind, EntryKind::Parent);
        assert_eq!(p.enter(), EnterResult::Entered);
        assert_eq!(p.cwd, crate::platform::canonicalize(t.path()).unwrap());
        assert_eq!(p.current().unwrap().name, "sub");
    }

    #[test]
    fn go_parent_restores_cursor_and_stops_at_root() {
        let t = tempfile::tempdir().unwrap();
        for d in ["a", "b", "c"] {
            fs::create_dir(t.path().join(d)).unwrap();
        }
        let mut p = Panel::new(t.path().join("c"));
        p.selected.insert("zz".into());
        assert!(p.go_parent());
        assert_eq!(p.current().unwrap().name, "c");
        assert!(p.selected.is_empty());
        let top = if cfg!(windows) { r"C:\" } else { "/" };
        let mut root = Panel::new(top);
        assert!(!root.go_parent());
        assert_eq!(
            root.cwd,
            crate::platform::canonicalize(Path::new(top)).unwrap()
        );
    }

    #[test]
    fn korean_dir_enter_and_go_parent() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("가나 다")).unwrap();
        fs::create_dir(t.path().join("나")).unwrap();
        let mut p = Panel::new(t.path());
        p.cursor = p.entries.iter().position(|e| e.name == "가나 다").unwrap();
        assert_eq!(p.enter(), EnterResult::Entered);
        assert!(p.cwd.ends_with("가나 다"));
        assert!(p.go_parent());
        assert_eq!(p.current().unwrap().name, "가나 다");
    }

    #[cfg(unix)]
    #[test]
    fn enter_unreadable_dir_keeps_location_and_sets_error() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("locked");
        fs::create_dir(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o000)).unwrap();
        let mut p = Panel::new(t.path());
        let cwd = p.cwd.clone();
        p.cursor = 1;
        p.selected.insert("keep".into());
        let r = p.enter();
        let readable = fs::read_dir(&d).is_ok();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        if !readable {
            assert_eq!(r, EnterResult::Nothing);
            assert_eq!(p.cwd, cwd);
            assert_eq!(names(&p), vec!["..", "locked"]);
            assert_eq!(p.cursor, 1);
            assert_eq!(p.selected.len(), 1);
            assert!(p.error.is_some());
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_load_and_enter() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let bad = std::ffi::OsStr::from_bytes(b"bad\xff");
        if fs::create_dir(t.path().join(bad)).is_err() {
            return; // filesystem (e.g. APFS) rejects non-UTF-8 names
        }
        fs::write(t.path().join(bad).join("in"), "").unwrap();
        fs::write(t.path().join(std::ffi::OsStr::from_bytes(b"f\xfe")), "").unwrap();
        let mut p = Panel::new(t.path());
        assert!(p.error.is_none());
        assert_eq!(p.entries.len(), 3);
        p.cursor = p
            .entries
            .iter()
            .position(|e| e.kind == EntryKind::Dir)
            .unwrap();
        assert_eq!(p.enter(), EnterResult::Entered);
        assert!(p.error.is_none(), "{:?}", p.error);
        assert!(p.cwd.ends_with(bad));
        assert_eq!(names(&p), vec!["..", "in"]);
        assert!(p.go_parent());
        assert_eq!(p.current().unwrap().kind, EntryKind::Dir);
        assert!(p.current().unwrap().name.starts_with("bad"));
        // file opens with exact path
        p.cursor = p.entries.len() - 1;
        let EnterResult::Opened(path) = p.enter() else {
            panic!("expected Opened")
        };
        assert!(path.exists());
    }

    #[test]
    fn paths_use_os_name_not_display_name() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        fs::write(t.path().join("realf"), "").unwrap();
        let mut p = Panel::new(t.path());
        for e in &mut p.entries {
            e.name = format!("shown-{}", e.name);
        }
        let i = p.entries.iter().position(|e| e.os_name == "realf").unwrap();
        p.cursor = i;
        assert_eq!(p.enter(), EnterResult::Opened(p.cwd.join("realf")));
        p.cursor = p.entries.iter().position(|e| e.os_name == "real").unwrap();
        assert_eq!(p.enter(), EnterResult::Entered);
        assert!(p.cwd.ends_with("real"));
        assert!(p.error.is_none());
    }

    #[test]
    fn partial_read_errors_are_counted() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("ok"), "").unwrap();
        let items: Vec<io::Result<OsString>> = vec![
            Ok("ok".into()),
            Err(io::Error::other("iter fail")),
            Ok("vanished".into()), // metadata fails: no such file
        ];
        let Listed {
            entries, skipped, ..
        } = build_listing(t.path(), items.into_iter(), false);
        assert_eq!(skipped, 2);
        let n: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(n, vec!["..", "ok"]);
    }

    #[test]
    fn hidden_dot_names_are_not_statted_when_hidden_are_off() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join(".h"), "").unwrap();
        fs::write(t.path().join("v"), "").unwrap();
        let calls = std::cell::RefCell::new(Vec::new());
        let stat = |p: &Path| {
            calls.borrow_mut().push(p.to_path_buf());
            fs::symlink_metadata(p)
        };
        let items = || vec![Ok(OsString::from(".h")), Ok(OsString::from("v"))].into_iter();
        let entries = build_listing_with(t.path(), items(), false, &stat).entries;
        assert_eq!(*calls.borrow(), vec![t.path().join("v")]);
        assert!(entries.iter().all(|e| e.name != ".h"));
        calls.borrow_mut().clear();
        let entries = build_listing_with(t.path(), items(), true, &stat).entries;
        assert_eq!(calls.borrow().len(), 2);
        assert!(entries.iter().any(|e| e.name == ".h"));
    }

    #[test]
    fn apply_listing_sets_partial_error_message() {
        let t = tempfile::tempdir().unwrap();
        let mut p = Panel::new(t.path());
        p.apply_listing(Listed::new(Vec::new(), 3));
        assert_eq!(p.error.as_deref(), Some("3개 항목을 읽지 못함"));
        p.apply_listing(Listed::new(Vec::new(), 0));
        assert!(p.error.is_none());
    }

    #[test]
    fn toggle_hidden_prunes_hidden_selection() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join(".hid"), "").unwrap();
        fs::write(t.path().join("vis"), "").unwrap();
        let mut p = Panel::new(t.path());
        p.toggle_hidden();
        p.selected.insert(".hid".into());
        p.toggle_hidden();
        assert!(p.selected.is_empty());
    }

    #[test]
    fn reload_prunes_deleted_selection_keeps_existing() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a"), "").unwrap();
        fs::write(t.path().join("b"), "").unwrap();
        let mut p = Panel::new(t.path());
        p.selected.insert("a".into());
        p.selected.insert("b".into());
        fs::remove_file(t.path().join("a")).unwrap();
        p.reload();
        assert_eq!(p.selected.len(), 1);
        assert!(p.selected.iter().all(|n| n == "b"));
    }

    #[test]
    fn ensure_visible_scrolls() {
        let (_t, mut p) = mk(19); // 20 entries
        p.cursor = 12;
        p.ensure_visible(5);
        assert_eq!(p.scroll, 8);
        p.cursor = 2;
        p.ensure_visible(5);
        assert_eq!(p.scroll, 2);
        p.cursor = 4;
        p.ensure_visible(5);
        assert_eq!(p.scroll, 2);
        let before = p.scroll;
        p.cursor = 19;
        p.ensure_visible(0);
        assert_eq!(p.scroll, before);
    }

    #[test]
    fn a_panel_shows_a_plain_path() {
        // Windows: no `\\?\` prefix from canonicalizing
        let t = tempfile::tempdir().unwrap();
        let p = Panel::new(t.path());
        assert!(!p.cwd.to_string_lossy().starts_with(r"\\?\"), "{:?}", p.cwd);
    }

    #[test]
    fn new_canonicalizes_relative_path() {
        let p = Panel::new(".");
        assert_eq!(
            p.cwd,
            crate::platform::canonicalize(&std::env::current_dir().unwrap()).unwrap()
        );
        assert!(p.cwd.is_absolute());
    }

    // ---- async loading ----

    fn load_of(req: &LoadRequest, show_hidden: bool) -> crate::loader::LoadResult {
        crate::loader::LoadResult {
            id: req.id,
            dir: req.dir.clone(),
            result: read_listing(&req.dir, show_hidden),
            sorted: Sort::default(),
            still_there: false,
        }
    }

    fn started(r: AsyncEnter) -> LoadRequest {
        match r {
            AsyncEnter::Load(req) => req,
            other => panic!("expected Load, got {other:?}"),
        }
    }

    fn tree() -> (tempfile::TempDir, Panel) {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("adir")).unwrap();
        fs::create_dir(t.path().join("bdir")).unwrap();
        fs::write(t.path().join("adir/inner"), "").unwrap();
        fs::write(t.path().join("f"), "").unwrap();
        let p = Panel::new(t.path());
        (t, p)
    }

    #[test]
    fn begin_enter_does_not_change_location_until_finish() {
        let (_t, mut p) = tree();
        let old = p.cwd.clone();
        p.selected.insert("f".into());
        p.cursor = 1;
        let req = started(p.begin_enter(5));
        assert_eq!(req.id, 5);
        assert_eq!(req.kind, LoadKind::Enter);
        assert_eq!(req.dir, old.join("adir"));
        assert_eq!(p.cwd, old);
        assert_eq!(p.loading.as_ref().unwrap().id, 5);
        p.space = Some((9, 9));
        assert!(p.finish_load(load_of(&req, false)));
        assert_eq!(p.space, None, "another folder: its own figure comes later");
        assert!(
            !p.set_space(5, &old, Some((1, 4))),
            "the folder left behind"
        );
        assert!(
            !p.set_space(4, &old.join("adir"), Some((1, 4))),
            "an older load"
        );
        assert!(p.set_space(5, &old.join("adir"), Some((1, 4))));
        assert_eq!(p.space, Some((1, 4)));
        assert_eq!(p.cwd, old.join("adir"));
        assert_eq!(p.cursor, 0);
        assert!(p.selected.is_empty());
        assert!(p.loading.is_none());
        assert_eq!(names(&p), vec!["..", "inner"]);
    }

    #[test]
    fn stale_result_is_ignored() {
        let (_t, mut p) = tree();
        let old = p.cwd.clone();
        p.cursor = 1;
        let first = started(p.begin_enter(1));
        p.cursor = 2;
        let second = started(p.begin_enter(2));
        assert!(!p.finish_load(load_of(&first, false)));
        assert_eq!(p.cwd, old);
        assert_eq!(p.loading.as_ref().unwrap().id, 2);
        assert!(p.finish_load(load_of(&second, false)));
        assert_eq!(p.cwd, old.join("bdir"));
    }

    #[test]
    fn result_without_request_is_ignored() {
        let (_t, mut p) = tree();
        let req = LoadRequest {
            id: 9,
            dir: p.cwd.join("adir"),
            focus: None,
            kind: LoadKind::Enter,
            location: None,
            quiet: false,
        };
        let old = p.cwd.clone();
        assert!(!p.finish_load(load_of(&req, false)));
        assert_eq!(p.cwd, old);
    }

    // ---- archives (HDIR-152) ----

    fn zip_in(dir: &Path, name: &str) -> PathBuf {
        use std::io::Write;
        let path = dir.join(name);
        let mut w = zip::ZipWriter::new(fs::File::create(&path).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("d/in side.txt", o).unwrap();
        w.write_all(b"x").unwrap();
        w.start_file("top.txt", o).unwrap();
        w.write_all(b"y").unwrap();
        w.finish().unwrap();
        path
    }

    /// Run `req` the way the loader does: from the panel's location, or the
    /// one the request names.
    fn archive_load_of(p: &Panel, req: &LoadRequest) -> crate::loader::LoadResult {
        let loc = req.location.clone().unwrap_or_else(|| p.location.clone());
        crate::loader::LoadResult {
            id: req.id,
            dir: req.dir.clone(),
            result: loc.vfs().list(&req.dir, false),
            sorted: Sort::default(),
            still_there: false,
        }
    }

    #[test]
    fn open_archive_switches_the_location_when_the_load_lands() {
        let (_t, mut p) = tree();
        let z = zip_in(&p.cwd.clone(), "a b.zip");
        let before = p.cwd.clone();
        let req = p.begin_open_archive(3, z.clone(), crate::archive::Kind::Zip);
        assert_eq!(req.dir, z);
        assert!(matches!(req.location, Some(Location::Archive(_))));
        assert_eq!(p.location, Location::Local, "not yet");
        assert_eq!(p.cwd, before);
        assert!(p.finish_load(archive_load_of(&p, &req)));
        assert!(p.location.is_archive());
        assert_eq!(p.cwd, z);
        assert_eq!(names(&p), vec!["..", "d", "top.txt"]);
        assert_eq!(p.real_cwd(), before);
    }

    #[test]
    fn a_broken_archive_leaves_the_panel_where_it_was() {
        let (_t, mut p) = tree();
        let bad = p.cwd.join("bad.zip");
        fs::write(&bad, "not a zip").unwrap();
        let before = p.cwd.clone();
        let req = p.begin_open_archive(1, bad, crate::archive::Kind::Zip);
        assert!(p.finish_load(archive_load_of(&p, &req)));
        assert_eq!(p.location, Location::Local);
        assert_eq!(p.cwd, before);
        assert!(p.error.is_some());
        assert!(names(&p).contains(&"adir"));
    }

    #[test]
    fn folders_in_an_archive_enter_and_leave_like_folders() {
        let (_t, mut p) = tree();
        let z = zip_in(&p.cwd.clone(), "a.zip");
        let req = p.begin_open_archive(1, z.clone(), crate::archive::Kind::Zip);
        p.finish_load(archive_load_of(&p, &req));
        p.cursor = 1; // d
        let req = started(p.begin_enter(2));
        assert_eq!(req.dir, z.join("d"));
        assert!(req.location.is_none(), "still the same archive");
        assert!(p.finish_load(archive_load_of(&p, &req)));
        assert_eq!(names(&p), vec!["..", "in side.txt"]);
        let req = p.begin_parent(3).unwrap();
        assert_eq!(req.dir, z);
        assert!(req.location.is_none());
        assert!(p.finish_load(archive_load_of(&p, &req)));
        assert!(p.location.is_archive());
        assert_eq!(p.current().unwrap().name, "d", "back on the folder");
    }

    #[test]
    fn parent_at_the_top_of_an_archive_leaves_it_onto_the_archive_file() {
        let (_t, mut p) = tree();
        let z = zip_in(&p.cwd.clone(), "a.zip");
        let folder = p.cwd.clone();
        let req = p.begin_open_archive(1, z, crate::archive::Kind::Zip);
        p.finish_load(archive_load_of(&p, &req));
        p.cursor = 0; // ..
        let req = started(p.begin_enter(2));
        assert_eq!(req.dir, folder);
        assert_eq!(req.focus, Some(OsString::from("a.zip")));
        assert_eq!(req.location, Some(Location::Local));
        assert!(p.location.is_archive(), "until the folder is read");
        assert!(p.finish_load(archive_load_of(&p, &req)));
        assert_eq!(p.location, Location::Local);
        assert_eq!(p.cwd, folder);
        assert_eq!(p.current().unwrap().name, "a.zip");
    }

    #[test]
    fn a_failed_leave_keeps_the_archive() {
        let (_t, mut p) = tree();
        let z = zip_in(&p.cwd.clone(), "a.zip");
        let req = p.begin_open_archive(1, z, crate::archive::Kind::Zip);
        p.finish_load(archive_load_of(&p, &req));
        let req = p.begin_parent(2).unwrap();
        let failed = crate::loader::LoadResult {
            id: req.id,
            dir: req.dir.clone(),
            result: Err("gone".into()),
            sorted: Sort::default(),
            still_there: false,
        };
        assert!(p.finish_load(failed));
        assert!(p.location.is_archive());
        assert_eq!(p.error.as_deref(), Some("gone"));
        assert!(names(&p).contains(&"top.txt"));
    }

    #[test]
    fn begin_enter_file_opens_and_parent_at_root_is_nothing() {
        let (t, mut p) = tree();
        p.cursor = 3;
        assert_eq!(p.begin_enter(1), AsyncEnter::Opened(p.cwd.join("f")));
        assert!(p.loading.is_none());
        let _ = t;
        let mut root = Panel::new("/");
        assert!(root.begin_parent(1).is_none());
    }

    #[test]
    fn finish_load_failure_keeps_location_and_sets_error() {
        let (_t, mut p) = tree();
        let old = p.cwd.clone();
        p.cursor = 1;
        p.selected.insert("f".into());
        let req = started(p.begin_enter(1));
        fs::remove_dir_all(old.join("adir")).unwrap();
        assert!(p.finish_load(load_of(&req, false)));
        assert_eq!(p.cwd, old);
        assert!(p.error.is_some());
        assert!(p.selected.contains(OsStr::new("f")));
        assert!(p.loading.is_none());
        assert!(names(&p).contains(&"bdir"));
    }

    #[test]
    fn parent_load_restores_focus() {
        let (_t, mut p) = tree();
        let root = p.cwd.clone();
        p.cursor = 2;
        let req = started(p.begin_enter(1));
        p.finish_load(load_of(&req, false));
        let req = p.begin_parent(2).unwrap();
        assert_eq!(req.kind, LoadKind::Parent);
        assert_eq!(req.focus.as_deref(), Some(OsStr::new("bdir")));
        assert!(p.finish_load(load_of(&req, false)));
        assert_eq!(p.cwd, root);
        assert_eq!(p.current().unwrap().name, "bdir");
    }

    #[test]
    fn reload_load_keeps_cursor_by_name_and_prunes_selection() {
        let (t, mut p) = tree();
        p.cursor = 3;
        p.selected.insert("f".into());
        p.selected.insert("adir".into());
        let req = p.begin_reload(1, None);
        assert_eq!(req.kind, LoadKind::Reload);
        fs::create_dir(t.path().join("0new")).unwrap();
        fs::remove_dir_all(t.path().join("adir")).unwrap();
        assert!(p.finish_load(load_of(&req, false)));
        assert_eq!(p.current().unwrap().name, "f");
        assert!(p.selected.contains(OsStr::new("f")));
        assert!(!p.selected.contains(OsStr::new("adir")));
    }

    #[test]
    fn reload_load_focus_override_and_failure_keeps_listing() {
        let (t, mut p) = tree();
        let req = p.begin_reload(1, Some("bdir".into()));
        assert!(p.finish_load(load_of(&req, false)));
        assert_eq!(p.current().unwrap().name, "bdir");
        let req = p.begin_reload(2, None);
        let cwd = p.cwd.clone();
        fs::remove_dir_all(&cwd).unwrap();
        assert!(p.finish_load(load_of(&req, false)));
        assert!(p.error.is_some());
        assert!(names(&p).contains(&"f"));
        let _ = t;
    }

    #[test]
    fn toggle_hidden_load_shows_hidden() {
        let (t, mut p) = tree();
        fs::write(t.path().join(".hid"), "").unwrap();
        let req = p.begin_toggle_hidden(1);
        assert!(p.show_hidden);
        assert!(p.finish_load(load_of(&req, true)));
        assert!(names(&p).contains(&".hid"));
    }

    #[cfg(windows)]
    #[allow(clippy::permissions_set_readonly_false)] // Windows-only readonly attribute
    #[test]
    fn readonly_attribute_maps_to_mode_444_else_666() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("rw.txt"), "x").unwrap();
        fs::write(t.path().join("ro.txt"), "x").unwrap();
        let mut perm = fs::metadata(t.path().join("ro.txt")).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(t.path().join("ro.txt"), perm).unwrap();
        let p = Panel::new(t.path());
        let mode = |n: &str| p.entries.iter().find(|e| e.name == n).unwrap().mode;
        assert_eq!(mode("ro.txt"), 0o444);
        assert_eq!(mode("rw.txt"), 0o666);
        let mut perm = fs::metadata(t.path().join("ro.txt")).unwrap().permissions();
        perm.set_readonly(false);
        fs::set_permissions(t.path().join("ro.txt"), perm).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn hidden_attribute_hides_entries_like_dotfiles() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("plain.txt"), "x").unwrap();
        fs::write(t.path().join("secret.txt"), "x").unwrap();
        fs::write(t.path().join(".dot"), "x").unwrap();
        let st = std::process::Command::new("attrib")
            .arg("+h")
            .arg(t.path().join("secret.txt"))
            .status()
            .unwrap();
        assert!(st.success());
        let shown = read_listing(t.path(), false).unwrap().entries;
        let shown: Vec<_> = shown.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(shown, vec!["..", "plain.txt"]);
        let all = read_listing(t.path(), true).unwrap().entries;
        let hidden = |n: &str| all.iter().find(|e| e.name == n).unwrap().hidden;
        assert!(hidden("secret.txt") && hidden(".dot") && !hidden("plain.txt"));
    }

    mod sorting {
        use super::super::*;
        use std::time::{Duration, UNIX_EPOCH};

        fn e(name: &str, kind: EntryKind, size: u64, secs: u64) -> Entry {
            Entry {
                name: name.into(),
                os_name: name.into(),
                kind,
                size,
                modified: Some(UNIX_EPOCH + Duration::from_secs(secs)),
                mode: 0,
                hidden: false,
                extra: Default::default(),
            }
        }

        fn names(v: &[Entry]) -> Vec<&str> {
            v.iter().map(|e| e.name.as_str()).collect()
        }

        fn sample() -> Vec<Entry> {
            vec![
                e("..", EntryKind::Parent, 0, 0),
                e("b.txt", EntryKind::File, 30, 1),
                // a folder's own size means nothing to the user (APFS: grows
                // with its entries): folders sort by name for size
                e("Zdir", EntryKind::Dir, 4096, 5),
                e("a.rs", EntryKind::File, 10, 3),
                e("c", EntryKind::File, 20, 2),
                e("adir", EntryKind::Dir, 0, 9),
            ]
        }

        #[test]
        fn each_key_keeps_the_parent_and_folders_first() {
            let by = |key, reverse| {
                let mut v = sample();
                sort_entries(&mut v, Sort { key, reverse });
                names(&v).join(" ")
            };
            assert_eq!(by(SortKey::Name, false), ".. adir Zdir a.rs b.txt c");
            assert_eq!(by(SortKey::Name, true), ".. Zdir adir c b.txt a.rs");
            // no extension first, then by extension
            assert_eq!(by(SortKey::Ext, false), ".. adir Zdir c a.rs b.txt");
            // biggest first is the useful default for size
            assert_eq!(by(SortKey::Size, false), ".. adir Zdir b.txt c a.rs");
            assert_eq!(by(SortKey::Size, true), ".. Zdir adir a.rs c b.txt");
            // newest first for time
            assert_eq!(by(SortKey::Time, false), ".. adir Zdir a.rs c b.txt");
            assert_eq!(by(SortKey::Time, true), ".. Zdir adir b.txt c a.rs");
        }

        #[test]
        fn choosing_a_sort_keeps_the_cursor_and_later_listings_follow_it() {
            let t = tempfile::tempdir().unwrap();
            for (n, len) in [("a", 3), ("b", 1), ("c", 2)] {
                std::fs::write(t.path().join(n), "x".repeat(len)).unwrap();
            }
            let mut p = Panel::new(t.path());
            let at = |p: &Panel| p.current().unwrap().name.clone();
            let i = p.entries.iter().position(|e| e.name == "b").unwrap();
            p.cursor = i;
            p.set_sort(Sort {
                key: SortKey::Size,
                reverse: false,
            });
            assert_eq!(at(&p), "b", "the cursor stays on its file");
            let files: Vec<&str> = names(&p.entries)
                .into_iter()
                .filter(|n| *n != "..")
                .collect();
            assert_eq!(files, ["a", "c", "b"]);
            p.reload();
            let files: Vec<&str> = names(&p.entries)
                .into_iter()
                .filter(|n| *n != "..")
                .collect();
            assert_eq!(files, ["a", "c", "b"], "a reload keeps the order");
            assert_eq!(
                p.sort,
                Sort {
                    key: SortKey::Size,
                    reverse: false
                }
            );
        }
    }

    mod filter {
        use super::*;

        fn dir_with(files: &[&str]) -> tempfile::TempDir {
            let t = tempfile::tempdir().unwrap();
            for f in files {
                fs::write(t.path().join(f), "x").unwrap();
            }
            fs::create_dir(t.path().join("dirs")).unwrap();
            t
        }

        fn at(p: &Panel) -> String {
            p.current().unwrap().name.clone()
        }

        #[test]
        fn a_filter_narrows_the_list_and_keeps_the_parent() {
            let t = dir_with(&["a.rs", "B.RS", "c.md", "공백 파일.rs"]);
            let mut p = Panel::new(t.path());
            p.set_filter("rs");
            assert_eq!(
                names(&p),
                vec!["..", "dirs", "a.rs", "B.RS", "공백 파일.rs"]
            );
            p.set_filter("*.md");
            assert_eq!(names(&p), vec!["..", "c.md"]);
            p.set_filter("zzz");
            assert_eq!(names(&p), vec![".."]);
            assert_eq!(p.filter(), Some("zzz"));
        }

        #[test]
        fn an_empty_text_or_clear_restores_the_full_list() {
            let t = dir_with(&["a.rs", "c.md"]);
            let mut p = Panel::new(t.path());
            let full = names(&p).join(" ");
            p.set_filter("rs");
            p.set_filter("");
            assert_eq!(names(&p).join(" "), full);
            assert_eq!(p.filter(), None);
            p.set_filter("rs");
            p.clear_filter();
            assert_eq!(names(&p).join(" "), full);
            assert_eq!(p.filter(), None);
        }

        #[test]
        fn a_previewed_filter_keeps_the_selection_until_it_is_committed() {
            let t = dir_with(&["a.rs", "b.md"]);
            let mut p = Panel::new(t.path());
            p.selected.insert("a.rs".into());
            p.preview_filter("md");
            assert_eq!(names(&p), vec!["..", "b.md"]);
            assert_eq!(p.selected.len(), 1, "hidden but still selected");
            p.preview_filter("*");
            p.commit_filter();
            assert_eq!(p.selected.len(), 1, "it is shown again: kept");
            p.preview_filter("md");
            p.commit_filter();
            assert!(p.selected.is_empty());
        }

        #[test]
        fn a_blank_preview_leaves_no_typing_state_behind() {
            let t = dir_with(&["a.rs"]);
            let mut p = Panel::new(t.path());
            p.selected.insert("a.rs".into());
            p.preview_filter(" ");
            assert!(!p.editing && p.filter().is_none());
            p.reload();
            assert_eq!(p.selected.len(), 1, "the selection is not wiped");
            p.preview_filter("zz");
            p.preview_filter("");
            assert!(!p.editing);
            p.preview_filter("zz");
            p.clear_filter();
            assert!(!p.editing);
        }

        #[test]
        fn the_cursor_stays_on_its_entry_or_clamps() {
            let t = dir_with(&["a.rs", "b.md", "c.rs"]);
            let mut p = Panel::new(t.path());
            p.cursor = p.entries.iter().position(|e| e.name == "c.rs").unwrap();
            p.set_filter("rs");
            assert_eq!(at(&p), "c.rs");
            p.clear_filter();
            assert_eq!(at(&p), "c.rs", "back in the full list");
            p.cursor = p.entries.iter().position(|e| e.name == "b.md").unwrap();
            p.set_filter("rs");
            assert!(p.cursor < p.entries.len(), "clamped, not left outside");
        }

        #[test]
        fn hidden_entries_leave_the_selection() {
            let t = dir_with(&["a.rs", "b.md", "c.rs"]);
            let mut p = Panel::new(t.path());
            for n in ["a.rs", "b.md", "c.rs"] {
                p.selected.insert(n.into());
            }
            p.set_filter("rs");
            let mut sel: Vec<_> = p.selected.iter().cloned().collect();
            sel.sort();
            assert_eq!(sel, ["a.rs", "c.rs"], "b.md is not shown, so not selected");
            p.clear_filter();
            assert_eq!(p.selected.len(), 2, "it does not come back");
        }

        #[test]
        fn a_reload_keeps_the_filter_and_applies_it_to_the_new_listing() {
            let t = dir_with(&["a.rs", "b.md"]);
            let mut p = Panel::new(t.path());
            p.set_filter("rs");
            fs::write(t.path().join("new.rs"), "x").unwrap();
            fs::write(t.path().join("new.txt"), "x").unwrap();
            p.reload();
            assert_eq!(names(&p), vec!["..", "dirs", "a.rs", "new.rs"]);
            assert_eq!(p.filter(), Some("rs"));
            p.clear_filter();
            assert!(names(&p).contains(&"new.txt") && names(&p).contains(&"b.md"));
        }

        #[test]
        fn a_background_reload_keeps_it_and_a_folder_load_clears_it() {
            let t = dir_with(&["a.rs", "b.md"]);
            let mut p = Panel::new(t.path());
            p.set_filter("rs");
            let req = p.begin_reload(1, None);
            let res = LoadResult {
                id: 1,
                dir: req.dir.clone(),
                result: read_listing(&req.dir, false),
                sorted: Sort::default(),
                still_there: false,
            };
            assert!(p.finish_load(res));
            assert_eq!(names(&p), vec!["..", "dirs", "a.rs"]);
            let req = p.begin_change_dir(2, t.path().join("dirs"), None, LoadKind::Enter);
            let res = LoadResult {
                id: 2,
                dir: req.dir.clone(),
                result: read_listing(&req.dir, false),
                sorted: Sort::default(),
                still_there: false,
            };
            assert!(p.finish_load(res));
            assert_eq!(p.filter(), None, "another folder, no filter");
            assert_eq!(names(&p), vec![".."]);
        }

        #[test]
        fn going_to_another_folder_or_location_clears_it() {
            let t = dir_with(&["a.rs", "b.md"]);
            fs::write(t.path().join("dirs").join("z.md"), "x").unwrap();
            let mut p = Panel::new(t.path());
            p.set_filter("rs");
            p.cursor = p.entries.iter().position(|e| e.name == "dirs").unwrap();
            assert_eq!(p.enter(), EnterResult::Entered);
            assert_eq!(p.filter(), None);
            assert!(names(&p).contains(&"z.md"));
            p.set_filter("zzz");
            assert!(p.go_parent());
            assert_eq!(p.filter(), None);
            assert!(names(&p).contains(&"b.md"));
            p.set_filter("rs");
            p.set_location(Location::Local, t.path().to_path_buf());
            assert_eq!(p.filter(), None);
            assert!(p.entries.is_empty());
        }

        #[test]
        fn sorting_applies_to_the_filtered_view_and_survives_clearing() {
            let t = tempfile::tempdir().unwrap();
            for (n, len) in [("a.rs", 3), ("b.rs", 1), ("c.rs", 2), ("d.md", 9)] {
                fs::write(t.path().join(n), "x".repeat(len)).unwrap();
            }
            let mut p = Panel::new(t.path());
            p.set_filter("rs");
            p.cursor = p.entries.iter().position(|e| e.name == "b.rs").unwrap();
            p.set_sort(Sort {
                key: SortKey::Size,
                reverse: false,
            });
            assert_eq!(names(&p), vec!["..", "a.rs", "c.rs", "b.rs"]);
            assert_eq!(at(&p), "b.rs");
            p.clear_filter();
            assert_eq!(names(&p), vec!["..", "d.md", "a.rs", "c.rs", "b.rs"]);
        }

        #[test]
        fn a_failed_reload_does_not_drop_the_full_listing() {
            let t = dir_with(&["a.rs", "b.md"]);
            let mut p = Panel::new(t.path());
            p.set_filter("zzz");
            let req = p.begin_reload(1, None);
            let res = LoadResult {
                id: 1,
                dir: req.dir,
                result: Err("boom".into()),
                sorted: Sort::default(),
                still_there: false,
            };
            assert!(p.finish_load(res));
            assert_eq!(names(&p), vec![".."]);
            p.clear_filter();
            assert!(names(&p).contains(&"a.rs"), "the listing was not replaced");
        }

        #[test]
        fn select_all_takes_every_shown_item_but_the_parent_and_again_clears() {
            let t = dir_with(&["a.rs", "b.md"]);
            let mut p = Panel::new(t.path());
            p.selected.insert("gone.txt".into());
            assert_eq!(p.select_all(), 3, "a.rs, b.md and the folder dirs");
            assert_eq!(p.selected.len(), 3, "{:?}", p.selected);
            assert!(!p.selected.contains(std::ffi::OsStr::new("..")));
            assert!(p.selected.contains(std::ffi::OsStr::new("dirs")));
            // everything already selected: the same key clears it
            assert_eq!(p.select_all(), 0);
            assert!(p.selected.is_empty());
            // a filter limits it to what is shown ("rs" would show dirs too)
            p.set_filter("a.r");
            assert_eq!(p.select_all(), 1);
            assert!(p.selected.contains(std::ffi::OsStr::new("a.rs")));
        }

        #[test]
        fn select_matching_and_invert_touch_only_visible_files() {
            let t = dir_with(&["a.rs", "b.md", "c.rs"]);
            let mut p = Panel::new(t.path());
            p.set_filter("rs");
            assert_eq!(
                p.select_matching("*", true, now()),
                Ok(2),
                "folders are not taken by *"
            );
            assert_eq!(p.selected.len(), 2);
            assert_eq!(p.select_matching("a*", false, now()), Ok(1));
            assert_eq!(p.selected.len(), 1);
            p.invert_selection();
            assert_eq!(p.selected.len(), 1, "c.rs was selected, a.rs was not");
            assert!(p.selected.contains(std::ffi::OsStr::new("a.rs")));
            p.clear_filter();
            assert!(!p.selected.contains(std::ffi::OsStr::new("b.md")));
        }

        fn now() -> std::time::SystemTime {
            std::time::SystemTime::now()
        }

        /// `name -> size` files; modified `age` seconds ago when given.
        fn sized(files: &[(&str, u64, u64)]) -> tempfile::TempDir {
            let t = tempfile::tempdir().unwrap();
            for (name, size, age) in files {
                let f = fs::File::create(t.path().join(name)).unwrap();
                f.set_len(*size).unwrap();
                f.set_modified(now() - std::time::Duration::from_secs(*age))
                    .unwrap();
            }
            fs::create_dir(t.path().join("dirs")).unwrap();
            t
        }

        fn chosen(p: &Panel) -> Vec<String> {
            let mut v: Vec<String> = p
                .selected
                .iter()
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        }

        #[test]
        fn select_matching_by_size_and_time() {
            let t = sized(&[
                ("big.log", 20 << 20, 10),
                ("small.log", 5, 10),
                ("old.tmp", 5, 10 * 86_400),
                ("new.tmp", 5, 60),
            ]);
            let mut p = Panel::new(t.path());
            assert_eq!(
                p.select_matching("*.log >10M; *.tmp older:7d", true, now()),
                Ok(2)
            );
            assert_eq!(chosen(&p), ["big.log", "old.tmp"]);
            assert_eq!(p.select_matching("*.tmp", false, now()), Ok(2));
            assert_eq!(chosen(&p), ["big.log"]);
            assert_eq!(p.select_matching(">10M", false, now()), Ok(1));
            assert!(p.selected.is_empty());
        }

        #[test]
        fn folders_are_not_selected_by_size_but_by_dir() {
            let t = sized(&[("a", 5, 1)]);
            let mut p = Panel::new(t.path());
            assert_eq!(p.select_matching("<1G", true, now()), Ok(1));
            assert_eq!(chosen(&p), ["a"]);
            assert_eq!(p.select_matching("kind:dir", true, now()), Ok(1));
            assert_eq!(chosen(&p), ["a", "dirs"]);
        }

        #[test]
        fn a_bad_rule_is_an_error_and_changes_nothing() {
            let t = sized(&[("a.rs", 5, 1), ("b.rs", 5, 1)]);
            let mut p = Panel::new(t.path());
            p.select_matching("a*", true, now()).unwrap();
            assert!(p.select_matching("*.rs >10Q", true, now()).is_err());
            assert!(p.select_matching("*.rs newer:xx", false, now()).is_err());
            assert_eq!(chosen(&p), ["a.rs"]);
        }

        #[test]
        fn a_size_filter_narrows_the_list() {
            let t = sized(&[("big", 5000, 1), ("small", 5, 1)]);
            let mut p = Panel::new(t.path());
            p.set_filter(">1K");
            assert_eq!(names(&p), vec!["..", "big"]);
            assert!(!p.filter_invalid());
            p.set_filter("<1K ext:nope;small");
            assert_eq!(names(&p), vec!["..", "small"]);
        }

        #[test]
        fn a_half_typed_condition_filters_nothing_and_is_flagged() {
            let t = sized(&[("big", 5000, 1), ("small", 5, 1)]);
            let mut p = Panel::new(t.path());
            p.preview_filter(">1");
            assert!(!p.filter_invalid());
            p.preview_filter(">1K");
            assert_eq!(names(&p), vec!["..", "big"]);
            for bad in [">", ">1KK", "newer:", "big newer:7"] {
                p.preview_filter(bad);
                assert!(p.filter_invalid(), "{bad}");
                assert_eq!(
                    names(&p),
                    vec!["..", "dirs", "big", "small"],
                    "{bad}: shows everything"
                );
                assert_eq!(p.filter(), Some(bad), "the text is kept");
            }
            p.preview_filter(">1K");
            assert!(!p.filter_invalid());
            assert_eq!(names(&p), vec!["..", "big"]);
        }

        #[test]
        fn the_cursor_extension_selects_and_unselects_same_extension_files() {
            let t = sized(&[
                ("a.RS", 1, 1),
                ("b.rs", 1, 1),
                ("c.md", 1, 1),
                ("README", 1, 1),
                ("LICENSE", 1, 1),
            ]);
            let mut p = Panel::new(t.path());
            let go = |p: &mut Panel, n: &str| {
                p.cursor = p.entries.iter().position(|e| e.name == n).unwrap();
            };
            go(&mut p, "b.rs");
            assert_eq!(p.select_same_extension(true), Some(2));
            assert_eq!(chosen(&p), ["a.RS", "b.rs"], "folded, folders ignored");
            go(&mut p, "a.RS");
            assert_eq!(p.select_same_extension(false), Some(2));
            assert!(p.selected.is_empty());
            // no extension: every file without one
            go(&mut p, "README");
            assert_eq!(p.select_same_extension(true), Some(2));
            assert_eq!(chosen(&p), ["LICENSE", "README"]);
            // on a folder or `..` nothing happens
            go(&mut p, "dirs");
            assert_eq!(p.select_same_extension(true), None);
            go(&mut p, "..");
            assert_eq!(p.select_same_extension(true), None);
            assert_eq!(chosen(&p), ["LICENSE", "README"]);
        }

        #[test]
        fn the_cursor_extension_only_takes_shown_files() {
            let t = sized(&[("a.rs", 1, 1), ("b.rs", 1, 1), ("c.rs", 1, 1)]);
            let mut p = Panel::new(t.path());
            p.set_filter("a;b");
            p.cursor = 1;
            assert_eq!(p.select_same_extension(true), Some(2));
            p.clear_filter();
            assert_eq!(chosen(&p), ["a.rs", "b.rs"]);
        }

        fn link_entry(name: &str, size: u64) -> Entry {
            Entry {
                name: name.into(),
                os_name: name.into(),
                kind: EntryKind::Symlink {
                    target_is_dir: false,
                },
                size,
                modified: Some(now()),
                mode: 0o777,
                hidden: false,
                extra: Extra::default(),
            }
        }

        #[test]
        fn a_file_symlink_has_no_size_or_time_for_a_rule() {
            // lstat gives the link's own size (the path length, or 0 on
            // Windows) and time, not the file's
            let l = link_entry("l", 0);
            let s = subject(&l);
            assert_eq!((s.size, s.mtime), (None, None));
            let rule = |t: &str| crate::pattern::Rule::parse(t).unwrap();
            for t in ["=0", "<1G", ">=0", "newer:1d", "older:1d"] {
                assert!(!rule(t).selects(&s, now()), "{t}");
                assert!(!rule(t).filters(&s, now()), "{t}");
            }
            assert!(rule("l").selects(&s, now()), "by name it is a file");
        }

        #[cfg(unix)]
        #[test]
        fn a_real_symlink_is_never_taken_by_size_or_time_rules() {
            let t = sized(&[("target", 5, 1)]);
            std::os::unix::fs::symlink("target", t.path().join("lnk")).unwrap();
            let mut p = Panel::new(t.path());
            assert_eq!(p.select_matching("<1G", true, now()), Ok(1));
            assert_eq!(chosen(&p), ["target"]);
            assert_eq!(p.select_matching("newer:1d", true, now()), Ok(1));
            assert_eq!(p.select_matching("lnk", true, now()), Ok(1));
            assert_eq!(chosen(&p), ["lnk", "target"]);
        }

        #[test]
        fn time_filters_use_the_moment_the_filter_was_set() {
            // files are 3 hours old; "now" is fixed 5 hours back
            let t = sized(&[("a", 1, 3 * 3600), ("b", 1, 3 * 3600)]);
            let mut p = Panel::new(t.path());
            let then = now() - std::time::Duration::from_secs(5 * 3600);
            p.set_filter_at("older:1h", then);
            assert_eq!(names(&p), vec![".."], "not older than 1h as of `then`");
            // a reload (the time has moved on) neither shows them nor drops
            // anything from the selection
            p.reload();
            assert_eq!(names(&p), vec![".."]);
            p.set_filter_at("older:1h", now());
            assert_eq!(names(&p), vec!["..", "a", "b"]);
            p.selected.insert("a".into());
            p.reload();
            assert_eq!(names(&p), vec!["..", "a", "b"]);
            assert_eq!(chosen(&p), ["a"], "a reload keeps the selection");
        }

        #[test]
        fn filter_error_carries_the_parse_message() {
            let t = sized(&[("a", 1, 1)]);
            let mut p = Panel::new(t.path());
            assert_eq!(p.filter_error(), None);
            p.set_filter(">1Q");
            assert!(p.filter_error().unwrap().contains(">1Q"));
            p.set_filter(">1K");
            assert_eq!(p.filter_error(), None);
        }

        #[test]
        fn a_trailing_slash_selects_folders() {
            let t = dir_with(&["a.rs"]);
            let mut p = Panel::new(t.path());
            assert_eq!(p.select_matching("d*/", true, now()), Ok(1));
            assert!(p.selected.contains(std::ffi::OsStr::new("dirs")));
            p.select_matching("*", false, now()).unwrap();
            assert!(
                p.selected.contains(std::ffi::OsStr::new("dirs")),
                "* leaves folders"
            );
            p.select_matching("d*/", false, now()).unwrap();
            assert!(p.selected.is_empty());
        }
    }

    mod list {
        use super::*;
        use crate::feed::{ListSession, entries_from_hits};
        use crate::search::Hit;

        fn hit(rel: &Path) -> Hit {
            Hit {
                rel: rel.to_path_buf(),
                is_dir: false,
                line: None,
                ..Default::default()
            }
        }

        /// A root with `x/a.txt`, `y/a.txt` (same name), `d/` and `top.txt`;
        /// a panel on it with the cursor on `top.txt`, then fed those four.
        fn fed() -> (tempfile::TempDir, Panel) {
            let t = tempfile::tempdir().unwrap();
            for d in ["x", "y", "d"] {
                fs::create_dir(t.path().join(d)).unwrap();
            }
            fs::write(t.path().join("x/a.txt"), "XX").unwrap();
            fs::write(t.path().join("y/a.txt"), "Y").unwrap();
            fs::write(t.path().join("top.txt"), "T").unwrap();
            let mut p = Panel::new(t.path());
            let focus = p.entries.iter().position(|e| e.name == "top.txt").unwrap();
            p.cursor = focus;
            p.selected.insert("top.txt".into());
            let hits = vec![
                hit(&Path::new("x").join("a.txt")),
                hit(&Path::new("y").join("a.txt")),
                hit(Path::new("top.txt")),
            ];
            let session = Arc::new(ListSession::new(
                p.cwd.clone(),
                "*.txt".into(),
                false,
                Some("top.txt".into()),
            ));
            p.feed_list(session, entries_from_hits(&hits));
            (t, p)
        }

        fn keys(p: &Panel) -> Vec<OsString> {
            p.entries.iter().map(|e| e.os_name.clone()).collect()
        }

        #[test]
        fn feeding_shows_the_files_by_their_paths_and_keeps_cwd() {
            let (t, p) = fed();
            assert!(p.is_list());
            assert_eq!(p.cwd, crate::platform::canonicalize(t.path()).unwrap());
            assert_eq!(p.entries.len(), 3);
            let ax = Path::new("x").join("a.txt").into_os_string();
            let ay = Path::new("y").join("a.txt").into_os_string();
            assert!(keys(&p).contains(&ax) && keys(&p).contains(&ay));
            assert!(p.entries.iter().all(|e| e.kind != EntryKind::Parent));
            assert_eq!((p.cursor, p.scroll), (0, 0));
            assert!(
                p.selected.is_empty(),
                "the folder's selection is not the list's"
            );
            assert!(p.loading.is_none() && p.error.is_none());
            assert_eq!(p.list_rels().len(), 3);
        }

        #[test]
        fn two_files_of_one_name_are_two_entries_with_their_own_paths() {
            let (_t, mut p) = fed();
            let at =
                |p: &Panel, rel: &Path| p.entries.iter().position(|e| e.os_name == rel.as_os_str());
            let (ax, ay) = (Path::new("x").join("a.txt"), Path::new("y").join("a.txt"));
            p.cursor = at(&p, &ax).unwrap();
            let first = p.cwd.join(&p.current().unwrap().os_name);
            p.cursor = at(&p, &ay).unwrap();
            let second = p.cwd.join(&p.current().unwrap().os_name);
            assert_ne!(first, second);
            assert_eq!(fs::read_to_string(&first).unwrap(), "XX");
            assert_eq!(fs::read_to_string(&second).unwrap(), "Y");
            // selecting one leaves the other alone
            p.selected.insert(ax.clone().into_os_string());
            p.cursor = at(&p, &ay).unwrap();
            assert!(
                !p.selected
                    .contains(p.current().unwrap().os_name.as_os_str())
            );
        }

        #[test]
        fn enter_on_a_file_opens_its_own_path_and_on_a_folder_leaves_the_list() {
            let (t, mut p) = fed();
            let root = p.cwd.clone();
            p.cursor = p
                .entries
                .iter()
                .position(|e| e.os_name == Path::new("y").join("a.txt").as_os_str())
                .unwrap();
            assert_eq!(
                p.begin_enter(1),
                AsyncEnter::Opened(root.join("y").join("a.txt"))
            );
            fs::create_dir(t.path().join("d")).unwrap_or(());
            let mut q = p.clone();
            q.entries[0].kind = EntryKind::Dir;
            q.entries[0].os_name = "d".into();
            q.cursor = 0;
            let req = started(q.begin_enter(2));
            assert_eq!(req.dir, root.join("d"));
            assert_eq!(req.location, Some(Location::Local));
            assert_eq!(req.kind, LoadKind::Enter);
        }

        #[test]
        fn parent_goes_back_to_the_folder_with_the_cursor_where_it_was() {
            let (_t, mut p) = fed();
            let root = p.cwd.clone();
            let req = p.begin_parent(5).expect("a list always has a way back");
            assert_eq!(req.dir, root, "the searched folder, not its parent");
            assert_eq!(req.location, Some(Location::Local));
            assert_eq!(req.focus, Some(OsString::from("top.txt")));
            assert!(p.is_list(), "the list stays until the folder is read");
            assert!(p.finish_load(load_of(&req, false)));
            assert!(!p.is_list());
            assert_eq!(p.current().unwrap().name, "top.txt");
            assert_eq!(p.cwd, root);
        }

        #[test]
        fn a_reload_stays_a_list_and_any_other_move_leaves_it() {
            let (_t, mut p) = fed();
            let dir = p.cwd.clone();
            let req = p.begin_reload(3, None);
            assert_eq!(req.location, None, "read as the list, not as the folder");
            let other = p.begin_change_dir(4, dir.join("x"), None, LoadKind::Enter);
            assert_eq!(other.location, Some(Location::Local));
            let back = p.begin_change_dir(5, dir, None, LoadKind::Parent);
            assert_eq!(back.location, Some(Location::Local));
        }

        #[test]
        fn a_reload_result_replaces_the_list_with_the_files_still_there() {
            let (t, mut p) = fed();
            fs::remove_file(t.path().join("y/a.txt")).unwrap();
            let req = p.begin_reload(9, None);
            let vfs = crate::feed::ListVfs {
                root: p.cwd.clone(),
                rels: p.list_rels(),
            };
            let res = crate::loader::LoadResult {
                id: req.id,
                dir: req.dir.clone(),
                result: crate::vfs::Vfs::list(&vfs, &req.dir, false),
                sorted: Sort::default(),
                still_there: false,
            };
            assert!(p.finish_load(res));
            assert!(p.is_list());
            assert_eq!(p.entries.len(), 2);
            assert!(p.entries.iter().all(|e| e.size > 0), "stats are filled in");
        }

        #[test]
        fn the_whole_list_is_known_while_a_filter_hides_some() {
            let (_t, mut p) = fed();
            p.set_filter("top");
            assert_eq!(p.entries.len(), 1);
            assert_eq!(p.list_rels().len(), 3);
        }
    }

    // ---- HDIR-202: names Win32 would read as another item ----

    fn put(p: &mut Panel, name: &str) {
        p.cursor = p.entries.iter().position(|e| e.name == name).unwrap();
    }

    #[test]
    fn alias202_enter_and_parent_use_the_listed_folder() {
        let d = crate::testutil::AliasDir::look_alikes();
        for (dir, inner) in [("foo", "in_foo"), ("foo.", "in_dot"), ("foo ", "in_space")] {
            let mut p = Panel::new(d.at(""));
            let root = p.cwd.clone();
            put(&mut p, dir);
            assert_eq!(p.enter(), EnterResult::Entered, "{dir:?}");
            assert_eq!(names(&p), vec!["..", inner], "{dir:?}");
            assert!(p.go_parent());
            assert_eq!(p.cwd, root);
            assert_eq!(p.current().unwrap().name, dir);
        }
    }

    #[test]
    fn alias202_listing_and_entry_paths_are_each_their_own_item() {
        let d = crate::testutil::AliasDir::look_alikes();
        let p = Panel::new(d.at(""));
        for (name, size, text) in [
            ("a.txt", 1, "A"),
            ("a.txt.", 5, "A-dot"),
            ("a.txt ", 7, "A-space"),
        ] {
            let e = p.entries.iter().find(|e| e.name == name).unwrap();
            assert_eq!(e.size, size, "{name:?}");
            assert_eq!(
                fs::read_to_string(p.entry_path(e)).unwrap(),
                text,
                "{name:?}"
            );
        }
    }

    #[test]
    fn alias202_a_reload_inside_a_dot_folder_reads_that_folder() {
        let d = crate::testutil::AliasDir::look_alikes();
        let mut p = Panel::new(d.at("foo."));
        d.file("foo./later", "x");
        p.reload();
        assert_eq!(names(&p), vec!["..", "in_dot", "later"]);
    }

    #[test]
    fn alias202_a_panel_opened_on_the_plain_spelling_shows_that_folder() {
        let d = crate::testutil::AliasDir::look_alikes();
        // as typed, as `hdir foo.` passes it (plain, not `\\?\`)
        for (dir, inner) in [("foo.", "in_dot"), ("foo ", "in_space"), ("foo", "in_foo")] {
            let p = Panel::new(d.root().join(dir));
            let names: Vec<&str> = p.entries.iter().map(|e| e.name.as_str()).collect();
            assert_eq!(names, vec!["..", inner], "{dir:?}");
        }
        for start in [
            crate::cmdline::canonical_dir(&d.root().join("foo.")).unwrap(),
            crate::cli::start_dir(Some(&d.root().join("foo."))).unwrap(),
        ] {
            assert_eq!(
                std::fs::read_to_string(start.join("in_dot")).unwrap(),
                "in_dot",
                "{start:?}"
            );
        }
    }

    #[test]
    fn home_and_end_three_step_stops_and_edge_cases() {
        let mk = |name: &str, kind: EntryKind, size: u64| Entry {
            name: name.into(),
            os_name: name.into(),
            kind,
            size,
            modified: None,
            mode: 0o644,
            hidden: false,
            extra: Default::default(),
        };
        let panel_with = |entries: Vec<Entry>| {
            let t = tempfile::tempdir().unwrap();
            let mut p = Panel::new(t.path().to_path_buf());
            p.entries = entries;
            p.cursor = 0;
            (t, p)
        };

        // 1. Empty listing
        let (_t, mut p) = panel_with(vec![]);
        p.end();
        assert_eq!(p.cursor, 0);
        p.home();
        assert_eq!(p.cursor, 0);

        // 2. Only `..`
        let (_t, mut p) = panel_with(vec![mk("..", EntryKind::Parent, 0)]);
        p.end();
        assert_eq!(p.cursor, 0);
        p.home();
        assert_eq!(p.cursor, 0);

        // 3. Only folders -> 1 press to last / 0
        let (_t, mut p) = panel_with(vec![
            mk("..", EntryKind::Parent, 0),
            mk("a_dir", EntryKind::Dir, 0),
            mk("b_dir", EntryKind::Dir, 0),
        ]);
        p.end();
        assert_eq!(p.cursor, 2);
        p.home();
        assert_eq!(p.cursor, 0);

        // 4. Only files (with `..`: `..` alone is NO folder group) -> 1 press
        let (_t, mut p) = panel_with(vec![
            mk("..", EntryKind::Parent, 0),
            mk("a.txt", EntryKind::File, 10),
            mk("b.txt", EntryKind::File, 20),
        ]);
        p.end();
        assert_eq!(p.cursor, 2);
        p.home();
        assert_eq!(p.cursor, 0);

        // 5. Folders + 1 file (first_file == last) -> 1 press both ways
        let (_t, mut p) = panel_with(vec![
            mk("..", EntryKind::Parent, 0),
            mk("a_dir", EntryKind::Dir, 0),
            mk("b_dir", EntryKind::Dir, 0),
            mk("only.txt", EntryKind::File, 10),
        ]);
        p.end();
        assert_eq!(p.cursor, 3);
        p.home();
        assert_eq!(p.cursor, 0);

        // 6. Folders + multiple files: 3 stops & held key (x4) stays at ends
        let (_t, mut p) = panel_with(vec![
            mk("..", EntryKind::Parent, 0),
            mk("a_dir", EntryKind::Dir, 0),
            mk("b_dir", EntryKind::Dir, 0),
            mk("a.txt", EntryKind::File, 10),
            mk("b.txt", EntryKind::File, 20),
            mk("c.txt", EntryKind::File, 30),
        ]);
        // From top (0): End -> first file (3) -> last (5) -> stays 5
        p.end();
        assert_eq!(p.cursor, 3);
        p.end();
        assert_eq!(p.cursor, 5);
        p.end();
        assert_eq!(p.cursor, 5);
        // From last (5): Home -> first file (3) -> top (0) -> stays 0
        p.home();
        assert_eq!(p.cursor, 3);
        p.home();
        assert_eq!(p.cursor, 0);
        p.home();
        assert_eq!(p.cursor, 0);

        // End x4 from middle of folders (1)
        p.cursor = 1;
        let mut seq = Vec::new();
        for _ in 0..4 {
            p.end();
            seq.push(p.cursor);
        }
        assert_eq!(seq, vec![3, 5, 5, 5]);

        // End x4 from middle of files (4)
        p.cursor = 4;
        seq.clear();
        for _ in 0..4 {
            p.end();
            seq.push(p.cursor);
        }
        assert_eq!(seq, vec![5, 5, 5, 5]);

        // Home x4 from middle of files (4)
        p.cursor = 4;
        seq.clear();
        for _ in 0..4 {
            p.home();
            seq.push(p.cursor);
        }
        assert_eq!(seq, vec![3, 0, 0, 0]);

        // Home x4 from middle of folders (1)
        p.cursor = 1;
        seq.clear();
        for _ in 0..4 {
            p.home();
            seq.push(p.cursor);
        }
        assert_eq!(seq, vec![0, 0, 0, 0]);

        // 7. Symlink to folder (group 1) and broken symlink (group 2)
        let mut syms = vec![
            mk("..", EntryKind::Parent, 0),
            mk(
                "dir_link",
                EntryKind::Symlink {
                    target_is_dir: true,
                },
                0,
            ),
            mk(
                "broken_link",
                EntryKind::Symlink {
                    target_is_dir: false,
                },
                0,
            ),
            mk("z.txt", EntryKind::File, 5),
        ];
        sort_entries(&mut syms, Sort::default());
        let (_t, mut p) = panel_with(syms);
        assert_eq!(p.entries[1].name, "dir_link");
        assert_eq!(p.entries[2].name, "broken_link");
        p.end();
        assert_eq!(p.entries[p.cursor].name, "broken_link");
        p.end();
        assert_eq!(p.entries[p.cursor].name, "z.txt");
        p.home();
        assert_eq!(p.entries[p.cursor].name, "broken_link");
        p.home();
        assert_eq!(p.entries[p.cursor].name, "..");

        // 8. Sorted by size and in reverse: groups stay separated
        let mut by_size = vec![
            mk("..", EntryKind::Parent, 0),
            mk("d1", EntryKind::Dir, 0),
            mk("d2", EntryKind::Dir, 0),
            mk("small.txt", EntryKind::File, 1),
            mk("mid.txt", EntryKind::File, 50),
            mk("big.txt", EntryKind::File, 1000),
        ];
        sort_entries(
            &mut by_size,
            Sort {
                key: SortKey::Size,
                reverse: true,
            },
        );
        let (_t, mut p) = panel_with(by_size);
        p.end();
        assert_eq!(p.cursor, 3);
        assert_eq!(p.entries[p.cursor].name, "small.txt");
        p.end();
        assert_eq!(p.cursor, 5);
        assert_eq!(p.entries[p.cursor].name, "big.txt");
        p.home();
        assert_eq!(p.cursor, 3);
        p.home();
        assert_eq!(p.cursor, 0);

        // 9. Filtered listing uses the shown rows
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("alpha_dir")).unwrap();
        fs::write(t.path().join("alpha_1.txt"), b"1").unwrap();
        fs::write(t.path().join("alpha_2.txt"), b"2").unwrap();
        fs::write(t.path().join("beta.txt"), b"3").unwrap();
        let mut p = Panel::new(t.path().to_path_buf());
        p.preview_filter("alpha");
        p.commit_filter();
        // Shown: .., alpha_dir, alpha_1.txt, alpha_2.txt
        p.cursor = 0;
        p.end();
        assert_eq!(p.current().unwrap().name, "alpha_1.txt");
        p.end();
        assert_eq!(p.current().unwrap().name, "alpha_2.txt");
        // Filter leaving only files -> 1 press
        p.preview_filter(".txt");
        p.commit_filter();
        p.cursor = 0;
        p.end();
        assert_eq!(p.current().unwrap().name, "beta.txt");
        p.home();
        assert_eq!(p.cursor, 0);

        // 10. Ungrouped listing falls back to 1-press Home/End
        let (_t, mut p) = panel_with(vec![
            mk("a.txt", EntryKind::File, 10),
            mk("b_dir", EntryKind::Dir, 0),
        ]);
        p.end();
        assert_eq!(p.cursor, 1);
        p.home();
        assert_eq!(p.cursor, 0);
    }
}
