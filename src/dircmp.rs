//! Folder compare (Ctrl+Y): two listings of folders go in, rows with a state
//! and a planned copy direction come out. Pure of the file system: the walk
//! that fills the listings is in [`crate::dircmp_fs`], the screen in
//! [`crate::dircmp_view`].
//!
//! Rules in short:
//! - Entries match by their path below each root, name by name, under a
//!   [`NameRule`] (case-blind on macOS / Windows, NFC = NFD on macOS).
//! - A folder present on both sides gets no row of its own; its entries do.
//! - A folder present on one side only (or a file on the other side) is ONE
//!   row carrying the total size of what it holds; its children get no rows.
//!   Copying it copies the whole folder.
//! - Files: size and modified time (within [`TOLERANCE`], for FAT / SMB), or
//!   with `content` the bytes of same-size files (the layer above decides
//!   that through a callback). Equal bytes are `Same` whatever the times;
//!   different bytes with times that agree are `Differs`, otherwise the
//!   newer one wins.
//! - Links compare by their target text and are never followed.
//! - Nothing here deletes: a plan holds copies only.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Modified times this close count as equal (FAT keeps 2 s steps).
pub const TOLERANCE: Duration = Duration::from_secs(2);

/// How names are matched across the two sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
            return format!("\u{0}{s:?}");
        };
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

    /// The matching key of `rel`, component by component.
    pub fn key(&self, rel: &Path) -> Vec<String> {
        rel.components().map(|c| self.part(c.as_os_str())).collect()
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
}

/// What the filter keys show and hide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    OnlyLeft,
    OnlyRight,
    Same,
    /// Left or right newer.
    Newer,
    /// Differs and type mismatch.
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
            State::Differs | State::TypeMismatch => Category::Different,
        }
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
        State::Same | State::Differs | State::TypeMismatch => Plan::Skip,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub left: Option<Entry>,
    pub right: Option<Entry>,
    pub state: State,
    pub plan: Plan,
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
    /// row that is the same or a type mismatch is never copied.
    pub fn can_plan(&self, plan: Plan) -> bool {
        match plan {
            Plan::Skip => true,
            _ if matches!(self.state, State::Same | State::TypeMismatch) => false,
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

/// One side of the listings, keyed and with the folders shown as one row
/// folded down.
struct Side {
    /// Matching key -> entry.
    kept: BTreeMap<Vec<String>, Entry>,
    /// Matching key -> the folder's own spelling, for every folder.
    dirs: HashMap<Vec<String>, PathBuf>,
}

/// Key every entry of one side. A second entry with a key already taken
/// (two names one rule folds together) gets a key of its own so that no row
/// is lost; it then has no partner.
fn keyed(list: &[Entry], rule: NameRule) -> Vec<(Vec<String>, &Entry)> {
    let mut seen: HashMap<Vec<String>, usize> = HashMap::new();
    list.iter()
        .map(|e| {
            let mut key = rule.key(&e.rel);
            let n = seen.entry(key.clone()).or_insert(0);
            if *n > 0
                && let Some(last) = key.last_mut()
            {
                last.push_str(&format!("\u{1}{n}"));
            }
            *n += 1;
            (key, e)
        })
        .collect()
}

fn kinds_of(list: &[(Vec<String>, &Entry)]) -> HashMap<Vec<String>, Kind> {
    list.iter()
        .map(|(k, e)| (k.clone(), e.kind.clone()))
        .collect()
}

fn side(list: &[(Vec<String>, &Entry)], other: &HashMap<Vec<String>, Kind>, opts: &Opts) -> Side {
    let dirs: HashMap<Vec<String>, PathBuf> = list
        .iter()
        .filter(|(_, e)| e.kind == Kind::Dir)
        .map(|(k, e)| (k.clone(), e.rel.clone()))
        .collect();
    // folders with no folder of that name on the other side are one row each
    let collapsed: HashSet<Vec<String>> = list
        .iter()
        .filter(|(k, e)| e.kind == Kind::Dir && other.get(k) != Some(&Kind::Dir))
        .map(|(k, _)| k.clone())
        .collect();
    let mut kept: BTreeMap<Vec<String>, Entry> = BTreeMap::new();
    let mut inside: HashMap<Vec<String>, u64> = HashMap::new();
    for (key, e) in list {
        if !opts.subdirs {
            // the top level only; a folder only to show a name clash
            let clash = e.kind == Kind::Dir && other.get(key).is_some_and(|k| *k != Kind::Dir);
            if key.len() > 1 || (e.kind == Kind::Dir && !clash) {
                continue;
            }
        }
        if let Some(outer) = (1..key.len())
            .map(|n| &key[..n])
            .find(|p| collapsed.contains(*p))
        {
            if e.kind == Kind::File {
                *inside.entry(outer.to_vec()).or_insert(0) += e.size;
            }
            continue;
        }
        kept.insert(key.clone(), (*e).clone());
    }
    for (key, e) in &mut kept {
        if e.kind == Kind::Dir {
            e.size = inside.get(key).copied().unwrap_or(0);
        }
    }
    Side { kept, dirs }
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
    let (lk, rk) = (keyed(left, opts.rule), keyed(right, opts.rule));
    let (l, r) = (
        side(&lk, &kinds_of(&rk), opts),
        side(&rk, &kinds_of(&lk), opts),
    );
    let mut keys: BTreeMap<Vec<String>, ()> = BTreeMap::new();
    keys.extend(l.kept.keys().map(|k| (k.clone(), ())));
    keys.extend(r.kept.keys().map(|k| (k.clone(), ())));
    let mut rows = Vec::new();
    for key in keys.into_keys() {
        let (le, re) = (l.kept.get(&key), r.kept.get(&key));
        let state = match (le, re) {
            (Some(a), Some(b)) => {
                if a.kind == Kind::Dir && b.kind == Kind::Dir {
                    continue; // its entries have the rows
                }
                let content = (opts.content
                    && a.kind == Kind::File
                    && b.kind == Kind::File
                    && a.size == b.size)
                    .then(|| same_content(a, b))
                    .flatten();
                classify(a, b, content, opts.tolerance)
            }
            (Some(_), None) => State::OnlyLeft,
            (None, Some(_)) => State::OnlyRight,
            (None, None) => continue,
        };
        let parent_key = &key[..key.len().saturating_sub(1)];
        let parent_of =
            |own: Option<&Entry>, dirs: &HashMap<Vec<String>, PathBuf>, other: Option<&Entry>| {
                match own {
                    Some(e) => e.rel.parent().map(Path::to_path_buf).unwrap_or_default(),
                    None if parent_key.is_empty() => PathBuf::new(),
                    None => dirs
                        .get(parent_key)
                        .cloned()
                        .or_else(|| other.and_then(|e| e.rel.parent().map(Path::to_path_buf)))
                        .unwrap_or_default(),
                }
            };
        rows.push(Row {
            left_parent: parent_of(le, &l.dirs, re),
            right_parent: parent_of(re, &r.dirs, le),
            left: le.cloned(),
            right: re.cloned(),
            state,
            plan: default_plan(state),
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

pub fn summarize(rows: &[Row]) -> Summary {
    let mut sum = Summary::default();
    for r in rows {
        sum.counts[r.state.category().index()] += 1;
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
}

/// The copies the rows plan, grouped by direction and folder (left to right
/// first), in row order.
pub fn plan_copies(rows: &[Row]) -> Vec<Batch> {
    let mut out: Vec<Batch> = Vec::new();
    for to_right in [true, false] {
        for r in rows {
            let (src, src_parent, dest_parent) = match (r.plan, to_right) {
                (Plan::ToRight, true) => (&r.left, &r.left_parent, &r.right_parent),
                (Plan::ToLeft, false) => (&r.right, &r.right_parent, &r.left_parent),
                _ => continue,
            };
            let Some(name) = src.as_ref().and_then(|e| e.rel.file_name()) else {
                continue;
            };
            let at = out.iter().position(|b| {
                b.to_right == to_right
                    && b.src_parent == *src_parent
                    && b.dest_parent == *dest_parent
            });
            match at {
                Some(i) => out[i].names.push(name.to_os_string()),
                None => out.push(Batch {
                    to_right,
                    src_parent: src_parent.clone(),
                    dest_parent: dest_parent.clone(),
                    names: vec![name.to_os_string()],
                }),
            }
        }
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
        assert_eq!(
            b,
            [
                Batch {
                    to_right: true,
                    src_parent: PathBuf::new(),
                    dest_parent: PathBuf::new(),
                    names: vec!["newdir".into(), "top".into()],
                },
                Batch {
                    to_right: true,
                    src_parent: "d".into(),
                    dest_parent: "d".into(),
                    names: vec!["a".into(), "b".into()],
                },
                Batch {
                    to_right: true,
                    src_parent: "keep".into(),
                    dest_parent: "keep".into(),
                    names: vec!["x".into()],
                },
                Batch {
                    to_right: false,
                    src_parent: PathBuf::new(),
                    dest_parent: PathBuf::new(),
                    names: vec!["rtop".into()],
                },
                Batch {
                    to_right: false,
                    src_parent: "d".into(),
                    dest_parent: "d".into(),
                    names: vec!["r".into()],
                },
            ]
        );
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
}
