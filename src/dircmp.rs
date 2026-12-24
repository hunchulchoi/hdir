//! Folder compare (Ctrl+Y): two listings of folders go in, rows with a state
//! and a planned copy direction come out. Pure of the file system: the walk
//! that fills the listings is in [`crate::dircmp_fs`], the screen in
//! [`crate::dircmp_view`].
//!
//! Rules in short:
//! - Entries match by their path below each root, name by name, under a
//!   [`NameRule`] (case-blind on macOS / Windows, NFC = NFD on macOS). Names
//!   that are spelled the same pair first; only what is left pairs by the
//!   folded name. Several names that fold together with no exact partner are
//!   `Ambiguous`: shown, never copied.
//! - A folder present on both sides gets no row of its own; its entries do.
//! - A folder present on one side only (or a file on the other side) is ONE
//!   row carrying the total size of what it holds; its children get no rows.
//!   Copying it copies the whole folder.
//! - A folder the walk could not look into on either side (unreadable, on
//!   another device, hidden on one side) is ONE `Unknown` row when the other
//!   side has the folder: what is in it is not known, so nothing there is
//!   planned or copied.
//! - Files: size and modified time (within [`TOLERANCE`], for FAT / SMB), or
//!   with `content` the bytes of same-size files (the layer above decides
//!   that through a callback). Equal bytes are `Same` whatever the times;
//!   different bytes with times that agree are `Differs`, otherwise the
//!   newer one wins.
//! - Links compare by their target text and are never followed.
//! - Nothing here deletes: a plan holds copies only.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Modified times this close count as equal (FAT keeps 2 s steps).
pub const TOLERANCE: Duration = Duration::from_secs(2);

/// Between the parts of a matching key (a NUL cannot be in a name). The
/// markers inside a part (`/p1`, `/L…`, a leading `/`) use `/`, which no
/// name can hold, so no real name can pass for one.
const SEP: char = '\0';

/// How names are matched across the two sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NameRule {
    /// `A` and `a` are one name.
    pub fold_case: bool,
    /// Composed and decomposed Hangul / accents are one name.
    pub nfc: bool,
}

impl NameRule {
    pub const EXACT: NameRule = NameRule {
        fold_case: false,
        nfc: false,
    };

    /// What the local file system does: case-blind on macOS and Windows,
    /// NFC = NFD on macOS only.
    pub fn platform() -> NameRule {
        NameRule {
            fold_case: cfg!(any(target_os = "macos", windows)),
            nfc: cfg!(target_os = "macos"),
        }
    }

    /// One path component as a matching key. A name that is not UTF-8 keeps
    /// its exact bytes (never folded into another name via U+FFFD).
    fn part(&self, s: &OsStr) -> String {
        let Some(text) = s.to_str() else {
            return format!("/{s:?}");
        };
        self.fold(text)
    }

    /// `text` as compared under this rule.
    pub fn fold(&self, text: &str) -> String {
        let composed;
        let text = if self.nfc && !text.is_ascii() {
            use unicode_normalization::UnicodeNormalization;
            composed = text.nfc().collect::<String>();
            composed.as_str()
        } else {
            text
        };
        if self.fold_case {
            text.to_lowercase()
        } else {
            text.to_string()
        }
    }

    /// The matching key of `rel`: its components joined by NUL.
    pub fn key(&self, rel: &Path) -> String {
        let mut out = String::new();
        for c in rel.components() {
            if !out.is_empty() {
                out.push(SEP);
            }
            out.push_str(&self.part(c.as_os_str()));
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symbolic link and its target text (never followed).
    Link(OsString),
}

/// One thing found below a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Path below the root, as the side spells it.
    pub rel: PathBuf,
    pub kind: Kind,
    /// Bytes of a file; for a folder shown as one row, the total of what it
    /// holds (the listing may leave it 0: [`compare`] adds it up).
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

/// Why the walk did not look into a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It could not be read (or only in part).
    Unreadable,
    /// It is on another filesystem (a mount, a share).
    OtherDevice,
    /// It is hidden and hidden entries are off.
    Hidden,
    /// A file whose bytes are only in the cloud: not compared by content.
    NotDownloaded,
    /// Its hidden folders could not all be looked through before a copy.
    HiddenUnchecked,
}

/// A folder the walk left unlooked, below its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub rel: PathBuf,
    pub why: Why,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    OnlyLeft,
    OnlyRight,
    Same,
    LeftNewer,
    RightNewer,
    /// Same time (within the tolerance) but another size or other bytes.
    Differs,
    /// A file on one side, a folder (or a link) on the other.
    TypeMismatch,
    /// A folder one side could not show: what is in it is not known.
    Unknown,
    /// Names that fold together with no exact partner: not told apart.
    Ambiguous,
}

/// What the filter keys show and hide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    OnlyLeft,
    OnlyRight,
    Same,
    /// Left or right newer.
    Newer,
    /// Differs, type mismatch, unknown and ambiguous.
    Different,
}

pub const CATEGORIES: [Category; 5] = [
    Category::OnlyLeft,
    Category::OnlyRight,
    Category::Same,
    Category::Newer,
    Category::Different,
];

impl Category {
    pub fn index(self) -> usize {
        CATEGORIES.iter().position(|c| *c == self).unwrap_or(0)
    }
}

impl State {
    pub fn category(self) -> Category {
        match self {
            State::OnlyLeft => Category::OnlyLeft,
            State::OnlyRight => Category::OnlyRight,
            State::Same => Category::Same,
            State::LeftNewer | State::RightNewer => Category::Newer,
            State::Differs | State::TypeMismatch | State::Unknown | State::Ambiguous => {
                Category::Different
            }
        }
    }

    /// States whose rows are never copied.
    fn never_copied(self) -> bool {
        matches!(
            self,
            State::Same | State::TypeMismatch | State::Unknown | State::Ambiguous
        )
    }
}

/// What Apply does with a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Copy left to right.
    ToRight,
    /// Copy right to left.
    ToLeft,
    Skip,
}

/// What a state plans before the user changes it.
pub fn default_plan(state: State) -> Plan {
    match state {
        State::OnlyLeft | State::LeftNewer => Plan::ToRight,
        State::OnlyRight | State::RightNewer => Plan::ToLeft,
        State::Same | State::Differs | State::TypeMismatch | State::Unknown | State::Ambiguous => {
            Plan::Skip
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub left: Option<Entry>,
    pub right: Option<Entry>,
    pub state: State,
    pub plan: Plan,
    /// For an `Unknown` row: why the folder was not looked into.
    pub why: Option<Why>,
    /// The folder holding the row below each root, as that side spells it
    /// (a side without the entry: as its own matching folder is spelled).
    pub left_parent: PathBuf,
    pub right_parent: PathBuf,
}

impl Row {
    /// The path to show: the left spelling if there is one.
    pub fn rel(&self) -> &Path {
        match (&self.left, &self.right) {
            (Some(e), _) | (None, Some(e)) => &e.rel,
            (None, None) => Path::new(""),
        }
    }

    /// Whether `plan` may be set: a direction needs its source side, and a
    /// row that is the same, a type mismatch, unknown or ambiguous is never
    /// copied.
    pub fn can_plan(&self, plan: Plan) -> bool {
        match plan {
            Plan::Skip => true,
            _ if self.state.never_copied() => false,
            Plan::ToRight => self.left.is_some(),
            Plan::ToLeft => self.right.is_some(),
        }
    }

    pub fn set_plan(&mut self, plan: Plan) -> bool {
        let ok = self.can_plan(plan);
        if ok {
            self.plan = plan;
        }
        ok
    }

    /// Space: a copy becomes a skip; a skip goes back to the state's default.
    pub fn toggle_skip(&mut self) {
        self.plan = if self.plan == Plan::Skip {
            default_plan(self.state)
        } else {
            Plan::Skip
        };
    }

    /// `=` / Del: no action.
    pub fn clear(&mut self) {
        self.plan = Plan::Skip;
    }
}

#[derive(Debug, Clone)]
pub struct Opts {
    pub rule: NameRule,
    /// Look into folders; off: only the top level files (and a name that is a
    /// file on one side, a folder on the other).
    pub subdirs: bool,
    /// Compare the bytes of same-size files (through the callback).
    pub content: bool,
    pub tolerance: Duration,
}

/// Whether one folder is the other or lies inside it (compare their
/// resolved paths: copying between them would be a loop).
pub fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// An entry with its matching key.
struct Keyed<'a> {
    key: String,
    e: &'a Entry,
    /// Several names fold to this one with no exact partner.
    ambiguous: bool,
}

fn last_name(e: &Entry) -> &OsStr {
    e.rel.file_name().unwrap_or_default()
}

/// `token` below the parent's key.
fn below(parent: &str, token: &str) -> String {
    if parent.is_empty() {
        token.to_string()
    } else {
        format!("{parent}{SEP}{token}")
    }
}

/// What the entries of one level share: the parent's key and the folded name.
type GroupKey = (String, String);
/// The entries of a group on each side, and whether the parent is ambiguous.
type Group = (Vec<usize>, Vec<usize>, bool);

/// Key both listings, one folder level at a time, so that an entry is only
/// ever paired inside the folder its parent was paired with. Within a folder
/// the folded name pairs one against one. Where one side has several names
/// that fold alike, spelled-alike names pair first; any other name that
/// shares its folded name with something on the other side, or with another
/// name on its own side, is flagged ambiguous (it could land on, or be taken
/// for, the other); a name alone stays an ordinary one-sided entry. Keys
/// grow from the parent's key, so what is below an unpaired or ambiguous
/// folder is below that folder's own key.
fn pair_keys<'a>(
    left: &'a [Entry],
    right: &'a [Entry],
    rule: NameRule,
) -> (Vec<Keyed<'a>>, Vec<Keyed<'a>>) {
    type Slot = Option<(String, bool)>;
    let by_rel = |list: &'a [Entry]| -> HashMap<&'a Path, usize> {
        list.iter()
            .enumerate()
            .map(|(i, e)| (e.rel.as_path(), i))
            .collect()
    };
    let (ml, mr) = (by_rel(left), by_rel(right));
    let mut kl: Vec<Slot> = vec![None; left.len()];
    let mut kr: Vec<Slot> = vec![None; right.len()];
    // by depth: parents are keyed before their children
    let mut levels: BTreeMap<usize, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    for (i, e) in left.iter().enumerate() {
        levels
            .entry(e.rel.components().count())
            .or_default()
            .0
            .push(i);
    }
    for (i, e) in right.iter().enumerate() {
        levels
            .entry(e.rel.components().count())
            .or_default()
            .1
            .push(i);
    }
    for (_, (li, ri)) in levels {
        let parent_of = |list: &[Entry], map: &HashMap<&Path, usize>, keys: &[Slot], i: usize| {
            match list[i].rel.parent() {
                Some(p) if !p.as_os_str().is_empty() => {
                    match map.get(p).and_then(|&j| keys[j].as_ref()) {
                        Some((k, a)) => (k.clone(), *a),
                        // a parent that is not listed: its folded path
                        None => (format!("{}/", rule.key(p)), false),
                    }
                }
                _ => (String::new(), false),
            }
        };
        let mut groups: BTreeMap<GroupKey, Group> = BTreeMap::new();
        for &i in &li {
            let (pk, pa) = parent_of(left, &ml, &kl, i);
            let g = groups
                .entry((pk, rule.part(last_name(&left[i]))))
                .or_default();
            g.0.push(i);
            g.2 |= pa;
        }
        for &j in &ri {
            let (pk, pa) = parent_of(right, &mr, &kr, j);
            let g = groups
                .entry((pk, rule.part(last_name(&right[j]))))
                .or_default();
            g.1.push(j);
            g.2 |= pa;
        }
        for ((pk, fk), (mut ls, mut rs, pa)) in groups {
            // spelled names in a fixed order: the result does not depend on
            // the order the folders were listed in
            ls.sort_by(|&a, &b| last_name(&left[a]).cmp(last_name(&left[b])));
            rs.sort_by(|&a, &b| last_name(&right[a]).cmp(last_name(&right[b])));
            if ls.len() <= 1 && rs.len() <= 1 {
                let key = below(&pk, &fk);
                for &i in &ls {
                    kl[i] = Some((key.clone(), pa));
                }
                for &j in &rs {
                    kr[j] = Some((key.clone(), pa));
                }
                continue;
            }
            let mut free_r = rs.clone();
            let mut left_over: Vec<usize> = Vec::new();
            let mut pairs = 0;
            for &i in &ls {
                let at = free_r
                    .iter()
                    .position(|&j| last_name(&right[j]) == last_name(&left[i]));
                match at {
                    Some(p) => {
                        let j = free_r.remove(p);
                        let token = if pairs == 0 {
                            fk.clone()
                        } else {
                            format!("{fk}/p{pairs}")
                        };
                        pairs += 1;
                        let key = below(&pk, &token);
                        kl[i] = Some((key.clone(), pa));
                        kr[j] = Some((key, pa));
                    }
                    None => left_over.push(i),
                }
            }
            if left_over.len() == 1 && free_r.len() == 1 {
                let key = below(&pk, &format!("{fk}/p{pairs}"));
                kl[left_over[0]] = Some((key.clone(), pa));
                kr[free_r[0]] = Some((key, pa));
                continue;
            }
            let ambiguous = pa
                || left_over.len() > 1
                || free_r.len() > 1
                || (!left_over.is_empty() && !rs.is_empty())
                || (!free_r.is_empty() && !ls.is_empty());
            for &i in &left_over {
                let token = format!("{fk}/L{:?}", last_name(&left[i]));
                kl[i] = Some((below(&pk, &token), ambiguous));
            }
            for &j in &free_r {
                let token = format!("{fk}/R{:?}", last_name(&right[j]));
                kr[j] = Some((below(&pk, &token), ambiguous));
            }
        }
    }
    let build = |list: &'a [Entry], keys: Vec<Slot>| -> Vec<Keyed<'a>> {
        list.iter()
            .zip(keys)
            .map(|(e, k)| {
                let (key, ambiguous) = k.unwrap_or_default();
                Keyed { key, e, ambiguous }
            })
            .collect()
    };
    (build(left, kl), build(right, kr))
}

/// The key a blocked folder has: its own entry's, or (a hidden folder has
/// none) its parent's key and its folded name. That last key can differ from
/// the one the other side's folder was paired under (several spellings): then
/// the folder is simply not found unknown (it shows as one-sided; the check
/// before each copy still applies). Left as it is: it needs a hidden folder
/// whose parent has several spellings.
fn blocked_key(list: &[Keyed], rule: NameRule, rel: &Path) -> Option<String> {
    if let Some(k) = list.iter().find(|k| k.e.rel == rel) {
        return Some(k.key.clone());
    }
    let parent = match rel.parent() {
        Some(p) if !p.as_os_str().is_empty() => list.iter().find(|k| k.e.rel == p)?.key.clone(),
        _ => String::new(),
    };
    Some(below(&parent, &rule.part(rel.file_name()?)))
}

/// One side after the folders shown as one row are folded down.
struct Side<'a> {
    /// Matching key -> entry, in name order.
    kept: BTreeMap<&'a str, &'a Entry>,
    /// Matching key -> the folder's own spelling, for every folder.
    dirs: HashMap<&'a str, &'a Path>,
    /// Matching key of a folder shown as one row -> bytes of what it holds.
    inside: HashMap<&'a str, u64>,
    ambiguous: HashSet<&'a str>,
}

/// The prefixes of a key that end a path part (the keys of its parents).
fn parents(key: &str) -> impl Iterator<Item = &str> {
    key.match_indices(SEP).map(move |(i, _)| &key[..i])
}

fn side<'a>(
    list: &'a [Keyed<'a>],
    other: &HashMap<&str, &Kind>,
    unknown: &HashSet<String>,
    opts: &Opts,
) -> Side<'a> {
    let dirs: HashMap<&str, &Path> = list
        .iter()
        .filter(|k| k.e.kind == Kind::Dir)
        .map(|k| (k.key.as_str(), k.e.rel.as_path()))
        .collect();
    // folders with no folder of that name on the other side are one row each
    // (unless the other side's folder is only unknown to us)
    let collapsed: HashSet<&str> = list
        .iter()
        .filter(|k| {
            k.e.kind == Kind::Dir
                && other.get(k.key.as_str()).copied() != Some(&Kind::Dir)
                && !unknown.contains(&k.key)
        })
        .map(|k| k.key.as_str())
        .collect();
    let mut kept: BTreeMap<&str, &Entry> = BTreeMap::new();
    let mut inside: HashMap<&str, u64> = HashMap::new();
    let mut ambiguous = HashSet::new();
    for k in list {
        let key = k.key.as_str();
        if !opts.subdirs {
            // the top level only; a folder only to show a name clash
            let clash = k.e.kind == Kind::Dir && other.get(key).is_some_and(|o| **o != Kind::Dir);
            if parents(key).next().is_some() || (k.e.kind == Kind::Dir && !clash) {
                continue;
            }
        }
        if parents(key).any(|p| unknown.contains(p)) {
            continue; // inside a folder nobody could look into
        }
        if let Some(outer) = parents(key).find(|p| collapsed.contains(p)) {
            if k.e.kind == Kind::File {
                *inside.entry(outer).or_insert(0) += k.e.size;
            }
            continue;
        }
        if k.ambiguous {
            ambiguous.insert(key);
        }
        kept.insert(key, k.e);
    }
    Side {
        kept,
        dirs,
        inside,
        ambiguous,
    }
}

fn kinds_of<'a>(list: &'a [Keyed<'a>]) -> HashMap<&'a str, &'a Kind> {
    list.iter().map(|k| (k.key.as_str(), &k.e.kind)).collect()
}

/// Rows of the two listings, sorted by name. `same_content(left, right)` is
/// asked for same-size files when `opts.content` is on: `Some(equal)`, or
/// `None` when the bytes could not be compared (the times decide then).
pub fn compare(
    left: &[Entry],
    right: &[Entry],
    opts: &Opts,
    same_content: &mut dyn FnMut(&Entry, &Entry) -> Option<bool>,
) -> Vec<Row> {
    compare_with(left, right, (&[], &[]), opts, same_content, &mut |_| {})
}

/// [`compare`] with the folders each walk left unlooked, and a hook told how
/// many pairs `same_content` will be asked about (before the first ask).
pub fn compare_with(
    left: &[Entry],
    right: &[Entry],
    blocked: (&[Blocked], &[Blocked]),
    opts: &Opts,
    same_content: &mut dyn FnMut(&Entry, &Entry) -> Option<bool>,
    on_total: &mut dyn FnMut(usize),
) -> Vec<Row> {
    let (lk, rk) = pair_keys(left, right, opts.rule);
    let (lkinds, rkinds) = (kinds_of(&lk), kinds_of(&rk));
    // folders one side could not show while the other has them
    let blocked_keys = |list: &[Blocked], keyed: &[Keyed]| -> HashMap<String, Why> {
        list.iter()
            .filter_map(|b| Some((blocked_key(keyed, opts.rule, &b.rel)?, b.why)))
            .collect()
    };
    let (bl, br) = (blocked_keys(blocked.0, &lk), blocked_keys(blocked.1, &rk));
    let mut unknown: HashSet<String> = HashSet::new();
    let mut why: HashMap<String, Why> = HashMap::new();
    for (k, w) in &bl {
        if rkinds.get(k.as_str()).copied() == Some(&Kind::Dir) {
            unknown.insert(k.clone());
            why.insert(k.clone(), *w);
        }
    }
    for (k, w) in &br {
        if lkinds.get(k.as_str()).copied() == Some(&Kind::Dir) {
            unknown.insert(k.clone());
            // an unreadable folder says more than a hidden one
            let w = if *w == Why::Hidden {
                why.get(k).copied().unwrap_or(*w)
            } else {
                *w
            };
            why.insert(k.clone(), w);
        }
    }
    let (l, r) = (
        side(&lk, &rkinds, &unknown, opts),
        side(&rk, &lkinds, &unknown, opts),
    );
    let keys: BTreeSet<&str> = l.kept.keys().chain(r.kept.keys()).copied().collect();
    let pairs: Vec<(&str, Option<&Entry>, Option<&Entry>)> = keys
        .into_iter()
        .map(|k| (k, l.kept.get(k).copied(), r.kept.get(k).copied()))
        .collect();
    let wants_bytes = |a: &Entry, b: &Entry| {
        opts.content && a.kind == Kind::File && b.kind == Kind::File && a.size == b.size
    };
    on_total(
        pairs
            .iter()
            .filter(|(k, a, b)| {
                !unknown.contains(*k) && matches!((a, b), (Some(a), Some(b)) if wants_bytes(a, b))
            })
            .count(),
    );
    let mut rows = Vec::with_capacity(pairs.len());
    for (key, le, re) in pairs {
        let mut row_why = None;
        let state = if unknown.contains(key) {
            row_why = why.get(key).copied();
            State::Unknown
        } else if l.ambiguous.contains(key) || r.ambiguous.contains(key) {
            State::Ambiguous
        } else {
            match (le, re) {
                (Some(a), Some(b)) => {
                    if a.kind == Kind::Dir && b.kind == Kind::Dir {
                        continue; // its entries have the rows
                    }
                    let content = wants_bytes(a, b).then(|| same_content(a, b)).flatten();
                    classify(a, b, content, opts.tolerance)
                }
                (Some(_), None) => State::OnlyLeft,
                (None, Some(_)) => State::OnlyRight,
                (None, None) => continue,
            }
        };
        // against something that is no folder it is a mismatch all the same;
        // why the folder is closed is still worth saying
        let away = |blocked: &HashMap<String, Why>| blocked.get(key) == Some(&Why::NotDownloaded);
        if state == State::TypeMismatch && (away(&bl) || away(&br)) {
            row_why = Some(Why::NotDownloaded);
        }
        let parent_key = key.rfind(SEP).map_or("", |p| &key[..p]);
        let parent_of =
            |own: Option<&Entry>, dirs: &HashMap<&str, &Path>, other: Option<&Entry>| match own {
                Some(e) => e.rel.parent().map(Path::to_path_buf).unwrap_or_default(),
                None if parent_key.is_empty() => PathBuf::new(),
                None => dirs
                    .get(parent_key)
                    .map(|p| p.to_path_buf())
                    .or_else(|| other.and_then(|e| e.rel.parent().map(Path::to_path_buf)))
                    .unwrap_or_default(),
            };
        let own = |e: Option<&Entry>, inside: &HashMap<&str, u64>| {
            e.map(|e| {
                let mut e = e.clone();
                if e.kind == Kind::Dir {
                    e.size = inside.get(key).copied().unwrap_or(0);
                }
                e
            })
        };
        rows.push(Row {
            left_parent: parent_of(le, &l.dirs, re),
            right_parent: parent_of(re, &r.dirs, le),
            left: own(le, &l.inside),
            right: own(re, &r.inside),
            state,
            plan: default_plan(state),
            why: row_why,
        });
    }
    rows
}

/// How two modified times compare.
#[derive(PartialEq)]
enum TimeOrder {
    /// Equal within the tolerance, or one is unknown.
    Equal,
    LeftNewer,
    RightNewer,
}

fn time_order(a: Option<SystemTime>, b: Option<SystemTime>, tol: Duration) -> TimeOrder {
    let (Some(a), Some(b)) = (a, b) else {
        return TimeOrder::Equal;
    };
    match a.duration_since(b) {
        Ok(d) if d > tol => TimeOrder::LeftNewer,
        Ok(_) => TimeOrder::Equal,
        Err(e) if e.duration() > tol => TimeOrder::RightNewer,
        Err(_) => TimeOrder::Equal,
    }
}

/// The state of two entries with the same name.
pub fn classify(l: &Entry, r: &Entry, content: Option<bool>, tolerance: Duration) -> State {
    match (&l.kind, &r.kind) {
        (Kind::File, Kind::File) => {
            let size_eq = l.size == r.size;
            if size_eq && content == Some(true) {
                return State::Same;
            }
            match time_order(l.mtime, r.mtime, tolerance) {
                TimeOrder::LeftNewer => State::LeftNewer,
                TimeOrder::RightNewer => State::RightNewer,
                TimeOrder::Equal if size_eq && content != Some(false) => State::Same,
                TimeOrder::Equal => State::Differs,
            }
        }
        (Kind::Link(a), Kind::Link(b)) if a == b => State::Same,
        (Kind::Link(_), Kind::Link(_)) => State::Differs,
        (Kind::Dir, Kind::Dir) => State::Same,
        _ => State::TypeMismatch,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// Rows per [`Category`] (see [`Category::index`]).
    pub counts: [usize; 5],
    pub to_right: Totals,
    pub to_left: Totals,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Totals {
    pub items: usize,
    pub bytes: u64,
}

/// Counts of every row, copy totals of the rows that `counted` lets in.
pub fn summarize_where(rows: &[Row], counted: impl Fn(&Row) -> bool) -> Summary {
    let mut sum = Summary::default();
    for r in rows {
        sum.counts[r.state.category().index()] += 1;
        if !counted(r) {
            continue;
        }
        let (totals, from) = match r.plan {
            Plan::ToRight => (&mut sum.to_right, &r.left),
            Plan::ToLeft => (&mut sum.to_left, &r.right),
            Plan::Skip => continue,
        };
        totals.items += 1;
        totals.bytes += from.as_ref().map_or(0, |e| e.size);
    }
    sum
}

pub fn summarize(rows: &[Row]) -> Summary {
    summarize_where(rows, |_| true)
}

/// Copies into one folder: what [`plan_copies`] hands the copy job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub to_right: bool,
    /// Folder holding the sources, below the source root.
    pub src_parent: PathBuf,
    /// Folder to copy into, below the destination root.
    pub dest_parent: PathBuf,
    /// Names of the sources inside `src_parent`.
    pub names: Vec<OsString>,
    /// For each name: the source and the destination entry (when there is
    /// one) as the compare saw them, to check before the copy.
    pub seen: Vec<(Entry, Option<Entry>)>,
}

/// The copies the rows plan, grouped by direction and folder (left to right
/// first, then by source folder, ties in row order).
pub fn plan_copies<'a>(rows: impl IntoIterator<Item = &'a Row>) -> Vec<Batch> {
    let mut out: Vec<Batch> = Vec::new();
    let mut at: HashMap<(bool, &Path, &Path), usize> = HashMap::new();
    for r in rows {
        let (to_right, src, dst, src_parent, dest_parent) = match r.plan {
            Plan::ToRight => (true, &r.left, &r.right, &r.left_parent, &r.right_parent),
            Plan::ToLeft => (false, &r.right, &r.left, &r.right_parent, &r.left_parent),
            Plan::Skip => continue,
        };
        let Some(src) = src else { continue };
        let Some(name) = src.rel.file_name() else {
            continue;
        };
        let i = *at
            .entry((to_right, src_parent.as_path(), dest_parent.as_path()))
            .or_insert_with(|| {
                out.push(Batch {
                    to_right,
                    src_parent: src_parent.clone(),
                    dest_parent: dest_parent.clone(),
                    names: Vec::new(),
                    seen: Vec::new(),
                });
                out.len() - 1
            });
        out[i].names.push(name.to_os_string());
        out[i].seen.push((src.clone(), dst.clone()));
    }
    // left to right first, folders in path order
    out.sort_by(|a, b| (!a.to_right, &a.src_parent).cmp(&(!b.to_right, &b.src_parent)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn t(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(1_000_000 + secs))
    }

    fn file(rel: &str, size: u64, secs: u64) -> Entry {
        Entry {
            rel: PathBuf::from(rel),
            kind: Kind::File,
            size,
            mtime: t(secs),
        }
    }

    fn dir(rel: &str) -> Entry {
        Entry {
            rel: PathBuf::from(rel),
            kind: Kind::Dir,
            size: 0,
            mtime: t(0),
        }
    }

    fn link(rel: &str, to: &str) -> Entry {
        Entry {
            rel: PathBuf::from(rel),
            kind: Kind::Link(OsString::from(to)),
            size: 0,
            mtime: t(0),
        }
    }

    fn opts(rule: NameRule) -> Opts {
        Opts {
            rule,
            subdirs: true,
            content: false,
            tolerance: TOLERANCE,
        }
    }

    fn cmp(l: &[Entry], r: &[Entry]) -> Vec<Row> {
        compare(l, r, &opts(NameRule::EXACT), &mut |_, _| None)
    }

    fn states(rows: &[Row]) -> Vec<(String, State)> {
        rows.iter()
            .map(|r| (r.rel().to_string_lossy().into_owned(), r.state))
            .collect()
    }

    #[test]
    fn every_state_is_told_apart() {
        let l = [
            file("only-l", 1, 0),
            file("same", 5, 10),
            file("l-newer", 5, 100),
            file("r-newer", 5, 10),
            file("differs", 5, 10),
            file("mismatch", 5, 10),
        ];
        let r = [
            file("only-r", 1, 0),
            file("same", 5, 10),
            file("l-newer", 5, 10),
            file("r-newer", 5, 100),
            file("differs", 6, 10),
            dir("mismatch"),
        ];
        let rows = cmp(&l, &r);
        assert_eq!(
            states(&rows),
            [
                ("differs".into(), State::Differs),
                ("l-newer".into(), State::LeftNewer),
                ("mismatch".into(), State::TypeMismatch),
                ("only-l".into(), State::OnlyLeft),
                ("only-r".into(), State::OnlyRight),
                ("r-newer".into(), State::RightNewer),
                ("same".into(), State::Same),
            ]
        );
    }

    #[test]
    fn times_within_the_tolerance_are_equal_and_beyond_it_are_not() {
        let tol = |dt: u64| {
            let rows = cmp(&[file("f", 5, 100 + dt)], &[file("f", 5, 100)]);
            rows[0].state
        };
        assert_eq!(tol(0), State::Same);
        assert_eq!(tol(2), State::Same, "exactly 2 s (FAT) is equal");
        assert_eq!(tol(3), State::LeftNewer);
        let rows = cmp(&[file("f", 5, 100)], &[file("f", 5, 103)]);
        assert_eq!(rows[0].state, State::RightNewer);
        // another size with times that agree: no newer side
        let rows = cmp(&[file("f", 5, 101)], &[file("f", 6, 100)]);
        assert_eq!(rows[0].state, State::Differs);
    }

    #[test]
    fn a_missing_time_leaves_size_to_decide() {
        let mut a = file("f", 5, 0);
        a.mtime = None;
        let b = file("f", 5, 50);
        assert_eq!(cmp(std::slice::from_ref(&a), &[b])[0].state, State::Same);
        let b = file("f", 6, 50);
        assert_eq!(cmp(&[a], &[b])[0].state, State::Differs);
    }

    #[test]
    fn content_compare_decides_same_size_files() {
        let l = [file("a", 5, 10), file("b", 5, 100), file("c", 5, 10)];
        let r = [file("a", 5, 10), file("b", 5, 10), file("c", 5, 100)];
        let mut asked = Vec::new();
        let mut o = opts(NameRule::EXACT);
        o.content = true;
        // a: same time, other bytes; b: newer but the same bytes; c: newer and other bytes
        let rows = compare(&l, &r, &o, &mut |a, _| {
            asked.push(a.rel.clone());
            Some(a.rel != Path::new("a") && a.rel != Path::new("c"))
        });
        assert_eq!(
            states(&rows),
            [
                ("a".into(), State::Differs),
                ("b".into(), State::Same),
                ("c".into(), State::RightNewer),
            ]
        );
        assert_eq!(asked.len(), 3);
    }

    #[test]
    fn content_is_not_read_for_other_sizes_or_when_off_and_unreadable_falls_back() {
        let mut asked = 0;
        let mut o = opts(NameRule::EXACT);
        o.content = true;
        let rows = compare(
            &[file("f", 5, 10), file("g", 5, 10)],
            &[file("f", 6, 10), file("g", 5, 99)],
            &o,
            &mut |_, _| {
                asked += 1;
                None // could not read: the times decide
            },
        );
        assert_eq!(asked, 1, "only g has the same size");
        assert_eq!(rows[0].state, State::Differs);
        assert_eq!(rows[1].state, State::RightNewer);
        // content off: never asked
        let mut asked = 0;
        compare(
            &[file("f", 5, 10)],
            &[file("f", 5, 10)],
            &opts(NameRule::EXACT),
            &mut |_, _| {
                asked += 1;
                None
            },
        );
        assert_eq!(asked, 0);
    }

    #[test]
    fn names_follow_the_case_rule() {
        let l = [file("Readme.TXT", 5, 10)];
        let r = [file("readme.txt", 5, 10)];
        let blind = NameRule {
            fold_case: true,
            nfc: false,
        };
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, State::Same);
        // the row shows the left spelling and keeps both
        assert_eq!(rows[0].rel(), Path::new("Readme.TXT"));
        assert_eq!(rows[0].right.as_ref().unwrap().rel, Path::new("readme.txt"));
        let rows = compare(&l, &r, &opts(NameRule::EXACT), &mut |_, _| None);
        assert_eq!(
            states(&rows),
            [
                ("Readme.TXT".into(), State::OnlyLeft),
                ("readme.txt".into(), State::OnlyRight)
            ]
        );
    }

    #[test]
    fn composed_and_decomposed_names_are_one_name_only_under_the_nfc_rule() {
        let nfc = "한글.txt".to_string();
        let nfd: String = {
            use unicode_normalization::UnicodeNormalization;
            nfc.nfd().collect()
        };
        assert_ne!(nfc, nfd);
        let l = [file(&nfc, 5, 10)];
        let r = [file(&nfd, 5, 10)];
        let on = NameRule {
            fold_case: false,
            nfc: true,
        };
        assert_eq!(compare(&l, &r, &opts(on), &mut |_, _| None).len(), 1);
        assert_eq!(cmp(&l, &r).len(), 2);
        // also inside a folder name
        let l = [dir(&nfc), file(&format!("{nfc}/a"), 1, 0)];
        let r = [dir(&nfd), file(&format!("{nfd}/a"), 1, 0)];
        let rows = compare(&l, &r, &opts(on), &mut |_, _| None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, State::Same);
    }

    #[test]
    fn the_platform_rule_matches_the_file_system() {
        let p = NameRule::platform();
        assert_eq!(p.fold_case, cfg!(any(target_os = "macos", windows)));
        assert_eq!(p.nfc, cfg!(target_os = "macos"));
    }

    #[cfg(unix)]
    #[test]
    fn names_that_are_not_utf8_never_match_another_name() {
        use std::os::unix::ffi::OsStrExt;
        let a = PathBuf::from(OsStr::from_bytes(b"x\xff1"));
        let b = PathBuf::from(OsStr::from_bytes(b"x\xff2"));
        let mk = |p: &PathBuf| Entry {
            rel: p.clone(),
            kind: Kind::File,
            size: 1,
            mtime: t(0),
        };
        let blind = NameRule {
            fold_case: true,
            nfc: true,
        };
        let rows = compare(&[mk(&a)], &[mk(&b)], &opts(blind), &mut |_, _| None);
        assert_eq!(rows.len(), 2, "both lossy names are x?1 / x?2");
        assert_eq!(rows[0].state, State::OnlyLeft);
        assert_eq!(rows[1].state, State::OnlyRight);
        let rows = compare(&[mk(&a)], &[mk(&a)], &opts(blind), &mut |_, _| None);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, State::Same);
    }

    #[test]
    fn two_names_one_side_folds_together_keep_their_rows() {
        let blind = NameRule {
            fold_case: true,
            nfc: false,
        };
        let l = [file("A", 1, 0), file("a", 2, 0)];
        let r = [file("a", 1, 0)];
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        assert_eq!(rows.len(), 2, "no row is lost");
        assert_eq!(rows.iter().filter(|r| r.right.is_some()).count(), 1);
    }

    #[test]
    fn a_folder_on_one_side_is_one_row_with_its_total_size() {
        let l = [
            dir("both"),
            file("both/x", 3, 0),
            dir("gone"),
            file("gone/a", 10, 0),
            dir("gone/sub"),
            file("gone/sub/b", 100, 0),
            link("gone/l", "a"),
        ];
        let r = [dir("both"), file("both/x", 3, 0)];
        let rows = cmp(&l, &r);
        assert_eq!(
            states(&rows),
            [
                ("both/x".into(), State::Same),
                ("gone".into(), State::OnlyLeft)
            ]
        );
        let g = &rows[1];
        assert_eq!(g.left.as_ref().unwrap().size, 110);
        assert_eq!(g.left.as_ref().unwrap().kind, Kind::Dir);
        // from the right side too
        let rows = cmp(&r, &l);
        assert_eq!(rows[1].state, State::OnlyRight);
        assert_eq!(rows[1].right.as_ref().unwrap().size, 110);
    }

    #[test]
    fn a_folder_against_a_file_is_one_mismatch_row_and_its_children_vanish() {
        let l = [dir("x"), file("x/a", 7, 0)];
        let r = [file("x", 1, 0)];
        let rows = cmp(&l, &r);
        assert_eq!(states(&rows), [("x".into(), State::TypeMismatch)]);
        assert_eq!(rows[0].left.as_ref().unwrap().size, 7);
    }

    #[test]
    fn nested_folders_compare_level_by_level() {
        let l = [
            dir("a"),
            dir("a/b"),
            file("a/b/f", 1, 0),
            file("a/b/g", 1, 0),
        ];
        let r = [dir("a"), dir("a/b"), file("a/b/f", 1, 0)];
        let rows = cmp(&l, &r);
        assert_eq!(
            states(&rows),
            [
                ("a/b/f".into(), State::Same),
                ("a/b/g".into(), State::OnlyLeft)
            ]
        );
    }

    #[test]
    fn without_subfolders_only_the_top_level_files_and_name_clashes_show() {
        let mut o = opts(NameRule::EXACT);
        o.subdirs = false;
        let l = [
            file("top", 1, 0),
            dir("both"),
            file("both/x", 1, 0),
            dir("lonely"),
            file("lonely/y", 1, 0),
            dir("clash"),
        ];
        let r = [file("top", 1, 0), dir("both"), file("clash", 1, 0)];
        let rows = compare(&l, &r, &o, &mut |_, _| None);
        assert_eq!(
            states(&rows),
            [
                ("clash".into(), State::TypeMismatch),
                ("top".into(), State::Same)
            ]
        );
    }

    #[test]
    fn links_compare_by_target_and_clash_with_files() {
        let rows = cmp(
            &[link("a", "x"), link("b", "x"), link("c", "x")],
            &[link("a", "x"), link("b", "y"), file("c", 1, 0)],
        );
        assert_eq!(
            states(&rows),
            [
                ("a".into(), State::Same),
                ("b".into(), State::Differs),
                ("c".into(), State::TypeMismatch)
            ]
        );
    }

    #[test]
    fn names_with_spaces_hangul_quotes_and_newlines_are_kept_whole() {
        let names = ["a b.txt", "한글 파일.txt", "it's \"q\".txt", "new\nline"];
        let l: Vec<Entry> = names.iter().map(|n| file(n, 1, 0)).collect();
        let rows = cmp(&l, &[]);
        assert_eq!(rows.len(), 4);
        let got: Vec<String> = rows
            .iter()
            .map(|r| r.rel().to_string_lossy().into())
            .collect();
        for n in names {
            assert!(got.contains(&n.to_string()), "{n}");
        }
    }

    #[test]
    fn plans_default_from_the_state() {
        assert_eq!(default_plan(State::OnlyLeft), Plan::ToRight);
        assert_eq!(default_plan(State::LeftNewer), Plan::ToRight);
        assert_eq!(default_plan(State::OnlyRight), Plan::ToLeft);
        assert_eq!(default_plan(State::RightNewer), Plan::ToLeft);
        for s in [State::Same, State::Differs, State::TypeMismatch] {
            assert_eq!(default_plan(s), Plan::Skip, "{s:?}");
        }
        let rows = cmp(&[file("a", 1, 0)], &[file("b", 1, 0)]);
        assert_eq!(rows[0].plan, Plan::ToRight);
        assert_eq!(rows[1].plan, Plan::ToLeft);
    }

    #[test]
    fn overrides_need_a_source_and_never_apply_to_same_or_mismatch() {
        let mut rows = cmp(
            &[
                file("only", 1, 0),
                file("diff", 1, 0),
                file("same", 1, 0),
                file("m", 1, 0),
            ],
            &[file("diff", 2, 0), file("same", 1, 0), dir("m")],
        );
        let by = |rows: &mut Vec<Row>, n: &str| {
            rows.iter().position(|r| r.rel() == Path::new(n)).unwrap()
        };
        let (only, diff, same, m) = (
            by(&mut rows, "only"),
            by(&mut rows, "diff"),
            by(&mut rows, "same"),
            by(&mut rows, "m"),
        );
        // a left-only row cannot go right to left
        assert!(!rows[only].set_plan(Plan::ToLeft));
        assert_eq!(rows[only].plan, Plan::ToRight);
        // differs has no default but takes either direction
        assert_eq!(rows[diff].plan, Plan::Skip);
        assert!(rows[diff].set_plan(Plan::ToLeft));
        assert_eq!(rows[diff].plan, Plan::ToLeft);
        assert!(rows[diff].set_plan(Plan::ToRight));
        // same and mismatch: no direction
        assert!(!rows[same].set_plan(Plan::ToRight));
        assert!(!rows[m].set_plan(Plan::ToLeft));
        assert_eq!(rows[same].plan, Plan::Skip);
        assert!(rows[same].set_plan(Plan::Skip));
    }

    #[test]
    fn space_toggles_skip_and_clear_drops_the_action() {
        let mut rows = cmp(&[file("a", 1, 0), file("d", 1, 0)], &[file("d", 2, 0)]);
        let d = rows.iter().position(|r| r.rel() == Path::new("d")).unwrap();
        let a = 1 - d;
        rows[a].toggle_skip();
        assert_eq!(rows[a].plan, Plan::Skip);
        rows[a].toggle_skip();
        assert_eq!(rows[a].plan, Plan::ToRight, "back to the default");
        rows[a].clear();
        assert_eq!(rows[a].plan, Plan::Skip);
        // differs: the default is a skip, so Space leaves it
        rows[d].toggle_skip();
        assert_eq!(rows[d].plan, Plan::Skip);
        rows[d].set_plan(Plan::ToLeft);
        rows[d].toggle_skip();
        assert_eq!(rows[d].plan, Plan::Skip);
    }

    #[test]
    fn the_summary_counts_categories_and_the_bytes_each_way() {
        let rows = cmp(
            &[
                file("ol", 100, 0),
                file("ln", 10, 100),
                file("same", 1, 0),
                file("df", 1, 0),
            ],
            &[
                file("or", 1000, 0),
                file("ln", 10, 0),
                file("same", 1, 0),
                file("df", 2, 0),
            ],
        );
        let s = summarize(&rows);
        let c = |c: Category| s.counts[c.index()];
        assert_eq!(c(Category::OnlyLeft), 1);
        assert_eq!(c(Category::OnlyRight), 1);
        assert_eq!(c(Category::Same), 1);
        assert_eq!(c(Category::Newer), 1);
        assert_eq!(c(Category::Different), 1);
        assert_eq!(
            s.to_right,
            Totals {
                items: 2,
                bytes: 110
            }
        );
        assert_eq!(
            s.to_left,
            Totals {
                items: 1,
                bytes: 1000
            }
        );
        // a skipped row leaves the totals
        let mut rows = rows;
        for r in &mut rows {
            r.clear();
        }
        let s = summarize(&rows);
        assert_eq!((s.to_right.items, s.to_left.items), (0, 0));
        assert_eq!(s.counts[Category::Same.index()], 1, "counts are of states");
    }

    #[test]
    fn copies_are_grouped_by_direction_and_folder() {
        let l = [
            dir("d"),
            file("d/a", 1, 0),
            file("d/b", 1, 0),
            file("top", 1, 0),
            dir("keep"),
            file("keep/x", 1, 100),
            dir("newdir"),
            file("newdir/k", 5, 0),
        ];
        let r = [
            dir("d"),
            file("d/r", 1, 0),
            file("rtop", 1, 0),
            dir("keep"),
            file("keep/x", 1, 0),
        ];
        let rows = cmp(&l, &r);
        let b = plan_copies(&rows);
        let shape: Vec<(bool, String, String, Vec<String>)> = b
            .iter()
            .map(|b| {
                (
                    b.to_right,
                    b.src_parent.to_string_lossy().into_owned(),
                    b.dest_parent.to_string_lossy().into_owned(),
                    b.names
                        .iter()
                        .map(|n| n.to_string_lossy().into_owned())
                        .collect(),
                )
            })
            .collect();
        let want = |r: bool, sp: &str, dp: &str, n: &[&str]| {
            (
                r,
                sp.to_string(),
                dp.to_string(),
                n.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            shape,
            [
                want(true, "", "", &["newdir", "top"]),
                want(true, "d", "d", &["a", "b"]),
                want(true, "keep", "keep", &["x"]),
                want(false, "", "", &["rtop"]),
                want(false, "d", "d", &["r"]),
            ]
        );
        // what each copy saw: the source, and the file it would replace
        let keep = &b[2];
        assert_eq!(keep.seen.len(), 1);
        assert!(keep.seen[0].0.mtime.is_some() && keep.seen[0].1.is_some());
    }

    #[test]
    fn the_destination_folder_keeps_the_destination_sides_spelling() {
        let blind = NameRule {
            fold_case: true,
            nfc: false,
        };
        let l = [dir("Docs"), file("Docs/new.txt", 1, 0)];
        let r = [dir("docs")];
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        let b = plan_copies(&rows);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].src_parent, Path::new("Docs"));
        assert_eq!(b[0].dest_parent, Path::new("docs"));
        assert_eq!(b[0].names, [OsString::from("new.txt")]);
        // an overwrite goes to the folder the existing file is in
        let l = [dir("Docs"), file("Docs/f", 1, 100)];
        let r = [dir("docs"), file("docs/F", 1, 0)];
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        let b = plan_copies(&rows);
        assert_eq!(b[0].dest_parent, Path::new("docs"));
    }

    #[test]
    fn a_plan_never_holds_skips_or_deletes() {
        let mut rows = cmp(&[file("a", 1, 0)], &[file("b", 1, 0)]);
        for r in &mut rows {
            r.clear();
        }
        assert!(plan_copies(&rows).is_empty());
        // names with a quote, a newline and Hangul pass through untouched
        let rows = cmp(&[file("한 \"글\"\n'x", 1, 0)], &[]);
        assert_eq!(
            plan_copies(&rows)[0].names,
            [OsString::from("한 \"글\"\n'x")]
        );
    }

    #[test]
    fn categories_group_the_states() {
        assert_eq!(State::LeftNewer.category(), Category::Newer);
        assert_eq!(State::RightNewer.category(), Category::Newer);
        assert_eq!(State::Differs.category(), Category::Different);
        assert_eq!(State::TypeMismatch.category(), Category::Different);
        assert_eq!(State::Same.category(), Category::Same);
        assert_eq!(State::OnlyLeft.category(), Category::OnlyLeft);
        assert_eq!(State::OnlyRight.category(), Category::OnlyRight);
    }

    // ---- review fixes: unknown folders, ambiguity, scale, overlap ----

    fn blocked(rel: &str, why: Why) -> Blocked {
        Blocked {
            rel: PathBuf::from(rel),
            why,
        }
    }

    fn cmp_blocked(l: &[Entry], r: &[Entry], bl: &[Blocked], br: &[Blocked]) -> Vec<Row> {
        compare_with(
            l,
            r,
            (bl, br),
            &opts(NameRule::EXACT),
            &mut |_, _| None,
            &mut |_| {},
        )
    }

    #[test]
    fn a_folder_the_walk_could_not_read_is_one_unknown_row_never_a_copy_plan() {
        // left/data holds a newer x; right/data could not be read (it looks empty)
        let l = [dir("data"), file("data/x", 5, 500), file("ok", 1, 0)];
        let r = [dir("data"), file("ok", 1, 0)];
        let rows = cmp_blocked(&l, &r, &[], &[blocked("data", Why::Unreadable)]);
        assert_eq!(
            states(&rows),
            [("data".into(), State::Unknown), ("ok".into(), State::Same)]
        );
        let d = &rows[0];
        assert_eq!(d.plan, Plan::Skip);
        assert_eq!(d.why, Some(Why::Unreadable));
        assert!(!d.can_plan(Plan::ToRight) && !d.can_plan(Plan::ToLeft));
        assert!(plan_copies(&rows).is_empty());
        // the same from the other side, and for a folder on another device
        let rows = cmp_blocked(&r, &l, &[blocked("data", Why::OtherDevice)], &[]);
        assert_eq!(rows[0].state, State::Unknown);
        assert_eq!(rows[0].why, Some(Why::OtherDevice));
        assert!(!rows[0].can_plan(Plan::ToLeft));
    }

    #[test]
    fn a_hidden_folder_one_side_skipped_is_unknown_but_hidden_on_both_is_nothing() {
        let l = [dir(".cfg")];
        let r = [dir(".cfg"), file(".cfg/y", 1, 0)];
        // left skipped it as hidden (no entry), right shows it: unknown
        let rows = cmp_blocked(&[], &r, &[blocked(".cfg", Why::Hidden)], &[]);
        assert_eq!(states(&rows), [(".cfg".into(), State::Unknown)]);
        // hidden on both sides: neither lists it and there is no row
        let rows = cmp_blocked(
            &[],
            &[],
            &[blocked(".cfg", Why::Hidden)],
            &[blocked(".cfg", Why::Hidden)],
        );
        assert!(rows.is_empty());
        let _ = l;
    }

    #[test]
    fn an_unreadable_folder_with_no_counterpart_is_still_a_one_sided_folder() {
        let l = [dir("only"), file("only/a", 3, 0)];
        let rows = cmp_blocked(&l, &[], &[blocked("only", Why::Unreadable)], &[]);
        assert_eq!(states(&rows), [("only".into(), State::OnlyLeft)]);
    }

    #[test]
    fn exact_names_pair_first_and_only_the_rest_fold() {
        let blind = NameRule {
            fold_case: true,
            nfc: false,
        };
        let l = [file("a.txt", 1, 0), file("A.txt", 2, 0)];
        let r = [file("A.txt", 2, 0)];
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        let by: Vec<(String, State)> = states(&rows);
        assert!(by.contains(&("A.txt".into(), State::Same)), "{by:?}");
        // a.txt would land on the name A.txt has on the right: not planned
        assert!(by.contains(&("a.txt".into(), State::Ambiguous)), "{by:?}");
        assert_eq!(rows.len(), 2);
        // the same either way round
        let rows = compare(&r, &l, &opts(blind), &mut |_, _| None);
        assert!(states(&rows).contains(&("A.txt".into(), State::Same)));
    }

    #[test]
    fn several_names_folding_together_without_an_exact_match_are_ambiguous() {
        use unicode_normalization::UnicodeNormalization;
        let nfc = "é.txt".to_string();
        let nfd: String = nfc.nfd().collect();
        let blind = NameRule {
            fold_case: true,
            nfc: true,
        };
        let l = [file(&nfc, 1, 0), file(&nfd, 1, 0)];
        let r = [file("É.txt", 1, 0)];
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        assert_eq!(rows.len(), 3);
        for row in &rows {
            assert_eq!(row.state, State::Ambiguous);
            assert_eq!(row.plan, Plan::Skip);
            assert!(!row.can_plan(Plan::ToRight) && !row.can_plan(Plan::ToLeft));
        }
        assert!(plan_copies(&rows).is_empty());
        assert_eq!(State::Ambiguous.category(), Category::Different);
        assert_eq!(State::Unknown.category(), Category::Different);
    }

    #[test]
    fn the_content_hook_learns_how_many_pairs_will_be_read() {
        let mut o = opts(NameRule::EXACT);
        o.content = true;
        let mut total = None;
        compare_with(
            &[file("a", 5, 0), file("b", 5, 0), file("c", 1, 0)],
            &[
                file("a", 5, 0),
                file("b", 6, 0),
                file("c", 1, 0),
                file("d", 1, 0),
            ],
            (&[], &[]),
            &o,
            &mut |_, _| Some(true),
            &mut |n| total = Some(n),
        );
        assert_eq!(total, Some(2), "a and c: same size on both sides");
    }

    #[test]
    fn a_plan_can_take_just_the_rows_it_is_given() {
        let rows = cmp(&[file("a", 1, 0), file("b", 1, 0)], &[]);
        assert_eq!(plan_copies(&rows[..1])[0].names, [OsString::from("a")]);
        let s = summarize_where(&rows, |r| r.rel() == Path::new("b"));
        assert_eq!(s.to_right.items, 1);
        assert_eq!(s.counts.iter().sum::<usize>(), 2, "counts are of all rows");
    }

    #[test]
    fn roots_that_overlap_are_told_apart_from_siblings() {
        assert!(overlap(Path::new("/a/b"), Path::new("/a/b")));
        assert!(overlap(Path::new("/a"), Path::new("/a/b/c")));
        assert!(overlap(Path::new("/a/b/c"), Path::new("/a")));
        assert!(!overlap(Path::new("/a/b"), Path::new("/a/bc")));
        assert!(!overlap(Path::new("/a/x"), Path::new("/a/y")));
    }

    #[test]
    fn fifty_thousand_folders_compare_and_plan_quickly() {
        let (mut l, mut r) = (Vec::new(), Vec::new());
        for i in 0..50_000 {
            let d = format!("dir{i:05}");
            l.push(dir(&d));
            r.push(dir(&d));
            l.push(file(&format!("{d}/f"), 1, 500));
            r.push(file(&format!("{d}/f"), 1, 0));
        }
        let start = std::time::Instant::now();
        let rows = cmp(&l, &r);
        let batches = plan_copies(&rows);
        let took = start.elapsed();
        assert_eq!(rows.len(), 50_000);
        assert_eq!(batches.len(), 50_000);
        assert_eq!(batches[0].src_parent, Path::new("dir00000"));
        assert_eq!(batches[49_999].src_parent, Path::new("dir49999"));
        assert!(took < Duration::from_secs(120), "took {took:?}");
    }

    // ---- pairing under folders that fold together ----

    fn fold() -> Opts {
        opts(NameRule {
            fold_case: true,
            nfc: false,
        })
    }

    /// Left A/x is newer; the right has both `a/x` and `A/x`, listed in either
    /// order. Only the exact pair A/x may be copied to.
    #[test]
    fn a_folder_that_folds_with_another_never_takes_its_children_in_either_listing_order() {
        let left = [dir("A"), file("A/x", 1, 1000)];
        let r1 = [dir("a"), file("a/x", 1, 10), dir("A"), file("A/x", 1, 10)];
        let r2 = [dir("A"), file("A/x", 1, 10), dir("a"), file("a/x", 1, 10)];
        let mut shapes = Vec::new();
        for right in [&r1[..], &r2[..]] {
            let rows = compare(&left, right, &fold(), &mut |_, _| None);
            let b = plan_copies(&rows);
            assert_eq!(b.len(), 1, "{b:?}");
            assert_eq!(b[0].dest_parent, Path::new("A"));
            assert_eq!(b[0].names, [OsString::from("x")]);
            let dst = b[0].seen[0].1.as_ref().unwrap();
            assert_eq!(dst.rel, Path::new("A/x"), "the exact partner");
            // nothing may touch a/x
            for r in &rows {
                if r.plan != Plan::Skip {
                    assert_ne!(
                        r.right.as_ref().map(|e| e.rel.as_path()),
                        Some(Path::new("a/x"))
                    );
                }
            }
            shapes.push(
                rows.iter()
                    .map(|r| (r.rel().to_path_buf(), r.state, r.plan))
                    .collect::<Vec<_>>(),
            );
        }
        assert_eq!(shapes[0], shapes[1], "the listing order changes nothing");
        // the stray a (and what is in it) is one Ambiguous row
        assert!(
            shapes[0]
                .iter()
                .any(|(p, s, _)| p == Path::new("a") && *s == State::Ambiguous)
        );
        assert!(shapes[0].iter().all(|(p, _, _)| p != Path::new("a/x")));
    }

    #[test]
    fn children_pair_inside_the_paired_folder_even_when_the_spelling_differs() {
        let l = [
            dir("Docs"),
            file("Docs/New.txt", 1, 500),
            file("Docs/b", 1, 0),
        ];
        let r = [
            dir("docs"),
            file("docs/new.TXT", 1, 0),
            file("docs/b", 1, 0),
        ];
        let rows = compare(&l, &r, &fold(), &mut |_, _| None);
        let by: Vec<_> = states(&rows);
        assert_eq!(
            by,
            [
                ("Docs/b".into(), State::Same),
                ("Docs/New.txt".into(), State::LeftNewer),
            ]
        );
        let b = plan_copies(&rows);
        assert_eq!(b[0].dest_parent, Path::new("docs"));
    }

    #[test]
    fn two_one_sided_names_that_would_land_on_one_name_are_ambiguous() {
        let l = [file("X", 1, 0), file("x", 2, 0)];
        let rows = compare(&l, &[], &fold(), &mut |_, _| None);
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|r| r.state == State::Ambiguous && r.plan == Plan::Skip)
        );
        assert!(plan_copies(&rows).is_empty());
        // one name alone is an ordinary one-sided file
        let rows = compare(&l[..1], &[], &fold(), &mut |_, _| None);
        assert_eq!(rows[0].state, State::OnlyLeft);
    }

    #[test]
    fn a_blocked_folder_is_found_by_its_paired_key_below_folding_parents() {
        let l = [dir("Data"), dir("Data/Sub"), file("Data/Sub/n", 1, 900)];
        let r = [dir("data"), dir("data/sub"), file("data/sub/n", 1, 0)];
        let rows = compare_with(
            &l,
            &r,
            (&[], &[blocked("data/sub", Why::Unreadable)]),
            &fold(),
            &mut |_, _| None,
            &mut |_| {},
        );
        assert_eq!(states(&rows), [("Data/Sub".into(), State::Unknown)]);
        // a hidden folder that has no entry on its side is found the same way
        let rows = compare_with(
            &[dir("Data")],
            &r,
            (&[blocked("Data/Sub", Why::Hidden)], &[]),
            &fold(),
            &mut |_, _| None,
            &mut |_| {},
        );
        assert!(
            rows.iter().any(|r| r.state == State::Unknown),
            "{:?}",
            states(&rows)
        );
    }

    #[test]
    fn names_that_look_like_key_markers_cannot_take_over_a_pairing() {
        // `x\u{1}p1` is a legal name on Unix; it must not become the key of
        // the second X/x pair, nor `\u{3}` / `\u{2}` a parent's
        let blind = NameRule {
            fold_case: true,
            nfc: false,
        };
        let l = [file("X", 1, 0), file("x", 1, 0)];
        let r = [
            file("X", 1, 0),
            file("x", 1, 0),
            file("x\u{1}p1", 1, 0),
            file("x\u{1}Lx", 1, 0),
            file("x\u{1}L\"x\"", 1, 0),
        ];
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        let by = states(&rows);
        assert_eq!(rows.len(), 5, "{by:?}");
        assert!(by.contains(&("X".into(), State::Same)), "{by:?}");
        assert!(by.contains(&("x".into(), State::Same)), "{by:?}");
        for n in ["x\u{1}p1", "x\u{1}Lx", "x\u{1}L\"x\""] {
            assert!(by.contains(&(n.into(), State::OnlyRight)), "{n:?} {by:?}");
        }
        // every right entry stays a distinct row: nothing is overwritten
        let mut seen: Vec<_> = rows
            .iter()
            .filter_map(|r| r.right.as_ref())
            .map(|e| e.rel.clone())
            .collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 5);
        // the same under a folder whose own key was formed from a marker name
        let l = [dir("d"), file("d/a", 1, 0)];
        let r = [
            dir("d\u{3}"),
            file("d\u{3}/a", 1, 0),
            dir("d"),
            file("d/a", 1, 0),
        ];
        let rows = compare(&l, &r, &opts(blind), &mut |_, _| None);
        assert!(states(&rows).contains(&("d/a".into(), State::Same)));
        assert!(states(&rows).contains(&("d\u{3}".into(), State::OnlyRight)));
    }

    #[test]
    fn a_file_against_a_folder_that_is_not_downloaded_says_why() {
        let l = [file("x", 1, 0)];
        let r = [dir("x")];
        let away = [blocked("x", Why::NotDownloaded)];
        for rows in [
            cmp_blocked(&l, &r, &[], &away),
            cmp_blocked(&r, &l, &away, &[]),
        ] {
            assert_eq!(rows[0].state, State::TypeMismatch);
            assert_eq!(rows[0].why, Some(Why::NotDownloaded));
        }
        let rows = cmp_blocked(&l, &r, &[], &[blocked("x", Why::Hidden)]);
        assert_eq!(rows[0].why, None);
    }
}
