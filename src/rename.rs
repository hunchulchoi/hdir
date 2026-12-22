//! Multi-rename (Ctrl+R): the rules, the preview plan, the order of the
//! renames and the engine that applies them. No terminal and no UI state:
//! the form is in [`crate::rename_view`].
//!
//! A new name comes from a template (`[N]` name without extension, `[E]`
//! extension, `[C]` counter, `[N2-5]` characters 2 to 5 of the name), then
//! one find / replace over the result.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use unicode_normalization::UnicodeNormalization;

/// Longest counter padding; a typed `999999999` must not hang the preview.
pub const MAX_DIGITS: usize = 20;
/// Longest file name: bytes on unix, UTF-16 units on Windows.
const NAME_MAX: usize = 255;

/// One thing to rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: OsString,
    /// Folders have no extension: `v1.2` is all name.
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    pub template: String,
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub ignore_case: bool,
    pub start: i64,
    pub step: i64,
    pub digits: usize,
    /// The target filesystem treats `a` and `A` as one name.
    pub fold_case: bool,
    /// Names must also be valid on Windows.
    pub windows: bool,
}

impl Default for Rules {
    fn default() -> Rules {
        Rules {
            template: "[N].[E]".into(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            ignore_case: false,
            start: 1,
            step: 1,
            digits: 1,
            fold_case: cfg!(any(windows, target_os = "macos")),
            windows: cfg!(windows),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Empty,
    Dot,
    Separator,
    /// Not a name this system (or Windows) can have.
    Invalid,
    TooLong,
    NonUtf8,
    /// Another item gets the same new name.
    Duplicate,
    /// An entry that is not being renamed has this name.
    Exists,
    /// A folder it lies in gets a new name too (a list of found files).
    Nested,
}

impl Problem {
    pub fn label(self) -> String {
        match self {
            Problem::Empty => crate::tr!("빈 이름", "empty name"),
            Problem::Dot => crate::tr!("사용할 수 없는 이름", "unusable name"),
            Problem::Separator => crate::tr!("경로 구분 문자 포함", "contains a path separator"),
            Problem::Invalid => crate::tr!("사용할 수 없는 문자", "unusable characters"),
            Problem::TooLong => crate::tr!("이름이 너무 김", "name too long"),
            Problem::NonUtf8 => crate::tr!("UTF-8이 아닌 이름", "name is not UTF-8"),
            Problem::Duplicate => crate::tr!("이름 중복", "duplicate name"),
            Problem::Exists => crate::tr!("이미 존재", "already exists"),
            Problem::Nested => crate::tr!(
                "들어 있는 폴더의 이름도 바뀜",
                "a folder it is in is renamed too"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Lossy display of the old name.
    pub old: String,
    pub new: String,
    pub problem: Option<Problem>,
}

impl Row {
    pub fn changed(&self) -> bool {
        self.old != self.new
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    pub rows: Vec<Row>,
    /// The rules cannot be used at all (a bad regex).
    pub error: Option<String>,
}

impl Plan {
    /// Something stops the batch: a bad rule or a row with a problem.
    pub fn blocked(&self) -> bool {
        self.error.is_some() || self.rows.iter().any(|r| r.problem.is_some())
    }

    pub fn changes(&self) -> usize {
        self.rows.iter().filter(|r| r.changed()).count()
    }

    /// Enter may apply it.
    pub fn ready(&self) -> bool {
        !self.blocked() && self.changes() > 0
    }

    /// `(old, new)` of the rows that change.
    pub fn pairs(&self) -> Vec<(String, String)> {
        self.rows
            .iter()
            .filter(|r| r.changed())
            .map(|r| (r.old.clone(), r.new.clone()))
            .collect()
    }
}

/// `(name without extension, extension)`. A leading dot is part of the name
/// (`.bashrc`), only the last dot splits (`a.tar.gz` -> `a.tar`, `gz`), and
/// folders have no extension.
pub fn split_name(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    match name.rfind('.') {
        Some(i) if i > 0 && i + 1 < name.len() => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

enum Tag {
    Name,
    Ext,
    Counter,
    /// Characters `from..=to` of the name (1-based); `to` open = to the end.
    Part(usize, Option<usize>),
}

fn parse_tag(inner: &str) -> Option<Tag> {
    match inner {
        "N" => return Some(Tag::Name),
        "E" => return Some(Tag::Ext),
        "C" => return Some(Tag::Counter),
        _ => {}
    }
    let rest = inner.strip_prefix('N')?;
    let num = |s: &str| -> Option<usize> {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().unwrap_or(usize::MAX))
    };
    match rest.split_once('-') {
        None => num(rest).map(|n| Tag::Part(n, Some(n))),
        Some(("", to)) => num(to).map(|t| Tag::Part(1, Some(t))),
        Some((from, "")) => num(from).map(|f| Tag::Part(f, None)),
        Some((from, to)) => Some(Tag::Part(num(from)?, Some(num(to)?))),
    }
}

/// The template with `[N]`, `[E]`, `[C]`, `[Na-b]` filled in. Anything else in
/// brackets stays as typed; a dot right before an empty `[E]` goes with it.
pub fn expand(template: &str, stem: &str, ext: &str, counter: &str) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    // the last thing written was a literal dot (for `.[E]` with no extension)
    let mut dot = false;
    let mut i = 0;
    while i < chars.len() {
        let tag = (chars[i] == '[')
            .then(|| chars[i + 1..].iter().position(|&c| c == ']'))
            .flatten()
            .and_then(|len| {
                let inner: String = chars[i + 1..i + 1 + len].iter().collect();
                parse_tag(&inner).map(|t| (t, len))
            });
        let Some((tag, len)) = tag else {
            out.push(chars[i]);
            dot = chars[i] == '.';
            i += 1;
            continue;
        };
        match tag {
            Tag::Name => out.push_str(stem),
            Tag::Ext if ext.is_empty() => {
                if dot {
                    out.pop();
                }
            }
            Tag::Ext => out.push_str(ext),
            Tag::Counter => out.push_str(counter),
            Tag::Part(from, to) => {
                let skip = from.saturating_sub(1);
                let take = to.map_or(usize::MAX, |t| t.saturating_sub(skip));
                out.extend(stem.chars().skip(skip).take(take));
            }
        }
        dot = false;
        i += len + 2;
    }
    out
}

fn counter_text(rules: &Rules, index: usize) -> String {
    let n = i64::try_from(index)
        .ok()
        .and_then(|i| rules.step.checked_mul(i))
        .map_or(i64::MAX, |d| rules.start.saturating_add(d));
    format!("{n:0w$}", w = rules.digits.min(MAX_DIGITS))
}

/// One find / replace, compiled once for the whole batch.
enum Finder {
    None,
    Plain { find: String, with: String },
    Regex { re: regex::Regex, with: String },
}

impl Finder {
    fn new(rules: &Rules) -> Result<Finder, String> {
        if rules.find.is_empty() {
            return Ok(Finder::None);
        }
        // names are matched composed: a Finder (NFD) name and a typed
        // (NFC) text are the same letters
        let find: String = rules.find.nfc().collect();
        if !rules.regex && !rules.ignore_case {
            return Ok(Finder::Plain {
                find,
                with: rules.replace.clone(),
            });
        }
        let pattern = if rules.regex {
            find
        } else {
            regex::escape(&find)
        };
        let pattern = if rules.ignore_case {
            format!("(?i){pattern}")
        } else {
            pattern
        };
        let re = regex::Regex::new(&pattern).map_err(|e| {
            // the first line of the message names the problem
            let first = e.to_string();
            first.lines().last().unwrap_or("").trim().to_string()
        })?;
        // plain text must not read `$` as a group
        let with = if rules.regex {
            rules.replace.clone()
        } else {
            rules.replace.replace('$', "$$")
        };
        Ok(Finder::Regex { re, with })
    }

    /// Find / replace on the composed form of `s`; a name it does not change
    /// stays exactly as it was (not recomposed).
    fn run(&self, s: &str) -> String {
        let composed: String = s.nfc().collect();
        let done = self.run_exact(&composed);
        if done == composed {
            s.to_string()
        } else {
            done
        }
    }

    fn run_exact(&self, s: &str) -> String {
        match self {
            Finder::None => s.to_string(),
            Finder::Plain { find, with } => s.replace(find.as_str(), with),
            Finder::Regex { re, with } => re.replace_all(s, with.as_str()).into_owned(),
        }
    }
}

/// How names are compared: exact, or the way a case-folding filesystem does.
fn key(name: &str, fold_case: bool) -> String {
    if fold_case {
        name.nfc().collect::<String>().to_lowercase()
    } else {
        name.to_string()
    }
}

fn name_problem(new: &str, rules: &Rules) -> Option<Problem> {
    if new.is_empty() {
        return Some(Problem::Empty);
    }
    if new == "." || new == ".." {
        return Some(Problem::Dot);
    }
    if new.contains('/') || (rules.windows && new.contains('\\')) {
        return Some(Problem::Separator);
    }
    if new.contains('\0') || (rules.windows && !crate::untar::windows_part_ok(new)) {
        return Some(Problem::Invalid);
    }
    // Windows counts UTF-16 units, the others bytes
    let len = if rules.windows {
        new.encode_utf16().count()
    } else {
        new.len()
    };
    (len > NAME_MAX).then_some(Problem::TooLong)
}

/// The new names (and what is wrong with them) for `items`, in order.
/// `existing` is every name in the folder.
pub fn plan(items: &[Item], rules: &Rules, existing: &[OsString]) -> Plan {
    let names = name_set(existing, rules.fold_case);
    plan_in(items, &vec![0; items.len()], rules, &[names])
}

/// The names in a folder as [`plan_in`] compares them. Made once per folder:
/// a preview is worked out at every key.
pub fn name_set(names: &[OsString], fold_case: bool) -> HashSet<String> {
    let key = |n: &OsString| key(&n.to_string_lossy(), fold_case);
    names.iter().map(key).collect()
}

/// [`plan`] for items of many folders: `folder[i]` is the folder of item `i`,
/// `existing` the names in each folder ([`name_set`]). A name is only taken within its own
/// folder; the counter goes on through all of them.
pub fn plan_in(
    items: &[Item],
    folder: &[usize],
    rules: &Rules,
    existing: &[HashSet<String>],
) -> Plan {
    let finder = match Finder::new(rules) {
        Ok(f) => f,
        Err(e) => {
            return Plan {
                rows: items
                    .iter()
                    .map(|it| {
                        let old = it.name.to_string_lossy().into_owned();
                        Row {
                            new: old.clone(),
                            old,
                            problem: None,
                        }
                    })
                    .collect(),
                error: Some(e),
            };
        }
    };
    let mut rows: Vec<Row> = items
        .iter()
        .enumerate()
        .map(|(i, it)| {
            let old = it.name.to_string_lossy().into_owned();
            let Some(name) = it.name.to_str() else {
                return Row {
                    new: old.clone(),
                    old,
                    problem: Some(Problem::NonUtf8),
                };
            };
            let (stem, ext) = split_name(name, it.is_dir);
            let made = expand(&rules.template, stem, ext, &counter_text(rules, i));
            let new = finder.run(&made);
            let problem = (new != old).then(|| name_problem(&new, rules)).flatten();
            Row { old, new, problem }
        })
        .collect();

    let fold = rules.fold_case;
    let mut counts: HashMap<(usize, String), usize> = HashMap::new();
    let mut moving: HashSet<(usize, String)> = HashSet::new();
    for (r, &at) in rows.iter().zip(folder) {
        *counts.entry((at, key(&r.new, fold))).or_default() += 1;
        moving.insert((at, key(&r.old, fold)));
    }
    for (r, &at) in rows
        .iter_mut()
        .zip(folder)
        .filter(|(r, _)| r.changed() && r.problem.is_none())
    {
        let k = (at, key(&r.new, fold));
        if counts.get(&k).copied().unwrap_or(0) > 1 {
            r.problem = Some(Problem::Duplicate);
        } else if existing[at].contains(&k.1) && !moving.contains(&k) {
            r.problem = Some(Problem::Exists);
        }
    }
    Plan { rows, error: None }
}

/// The renames to run, in a safe order, from `(old, new)` pairs: a name that
/// is another pair's source is freed first; a cycle (or a case-only change on
/// a case-folding filesystem) goes through a temporary name from `tmp`.
/// Linear in the number of pairs: a renumbering of thousands of files that
/// shifts every name by one must not stall the worker.
pub fn order_steps(
    pairs: &[(String, String)],
    fold_case: bool,
    tmp: &mut dyn FnMut(&str) -> String,
) -> Result<Vec<(String, String)>, String> {
    let mut items: Vec<(String, String)> = pairs.to_vec();
    let to_key: Vec<String> = pairs.iter().map(|p| key(&p.1, fold_case)).collect();
    // two pairs for one name can never both be done
    let mut targets = HashSet::new();
    if let Some(i) = to_key.iter().position(|k| !targets.insert(k)) {
        return Err(crate::tr!(
            "같은 이름이 두 번 나옴: {}",
            "The same name twice: {}",
            pairs[i].1
        ));
    }
    // how many pairs still have each name as their source
    let mut sources: HashMap<String, usize> = HashMap::new();
    for p in pairs {
        *sources.entry(key(&p.0, fold_case)).or_default() += 1;
    }
    // the pairs that wait for a name to be given up
    let mut waiting: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, k) in to_key.iter().enumerate() {
        waiting.entry(k.clone()).or_default().push(i);
    }
    // 0 waits, 1 is queued, 2 is done
    let mut state = vec![0u8; items.len()];
    let mut ready: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
    for (i, k) in to_key.iter().enumerate() {
        // a case-only change counts its own name as taken, so it parks
        if !sources.contains_key(k) {
            state[i] = 1;
            ready.push_back(i);
        }
    }
    let mut out = Vec::with_capacity(pairs.len() + 1);
    let mut scan = 0;
    let mut left = items.len();
    let mut parked = 0;
    // a name was given up: whoever waited for it may go
    let release = |k: String,
                   sources: &mut HashMap<String, usize>,
                   waiting: &mut HashMap<String, Vec<usize>>,
                   state: &mut [u8],
                   ready: &mut std::collections::VecDeque<usize>| {
        let Some(n) = sources.get_mut(&k) else {
            return;
        };
        *n -= 1;
        if *n > 0 {
            return;
        }
        sources.remove(&k);
        for w in waiting.remove(&k).unwrap_or_default() {
            if state[w] == 0 {
                state[w] = 1;
                ready.push_back(w);
            }
        }
    };
    while left > 0 {
        if let Some(i) = ready.pop_front() {
            let (from, to) = items[i].clone();
            state[i] = 2;
            left -= 1;
            out.push((from.clone(), to));
            release(
                key(&from, fold_case),
                &mut sources,
                &mut waiting,
                &mut state,
                &mut ready,
            );
            continue;
        }
        // everything left waits for something left: park the first (each
        // pair is parked at most once, or something is wrong)
        parked += 1;
        if parked > pairs.len() {
            return Err(
                crate::i18n::t("이름 순서를 정하지 못함", "Could not order the renames").into(),
            );
        }
        while state[scan] != 0 {
            scan += 1;
        }
        let from = items[scan].0.clone();
        let t = tmp(&from);
        out.push((from.clone(), t.clone()));
        items[scan].0 = t.clone();
        *sources.entry(key(&t, fold_case)).or_default() += 1;
        release(
            key(&from, fold_case),
            &mut sources,
            &mut waiting,
            &mut state,
            &mut ready,
        );
    }
    Ok(out)
}

/// A batch that stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchError {
    /// What to tell the user (the step that failed, and what is left).
    pub message: String,
    /// Just the step that failed, for places that list the leftovers apart.
    pub cause: String,
    /// Everything done was put back.
    pub rolled_back: bool,
    /// Names the rollback could not put back: `(where it is now, where it was)`.
    pub stranded: Vec<(String, String)>,
    /// The files that are not where they were: `(path before, path now)`. A
    /// list of found files follows them.
    pub moved: Vec<(PathBuf, PathBuf)>,
}

/// The item `name` in `dir`, spelled so that Win32 reads that very name.
fn at(dir: &Path, name: &str) -> std::path::PathBuf {
    crate::platform::join_exact(dir, std::ffi::OsStr::new(name))
}

/// Run `steps` in `dir` with `rename`; when one fails, undo the done ones in
/// reverse.
pub fn apply_steps(
    dir: &Path,
    steps: &[(String, String)],
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), BatchError> {
    for (n, (from, to)) in steps.iter().enumerate() {
        let Err(e) = rename(&at(dir, from), &at(dir, to)) else {
            continue;
        };
        let mut stranded = Vec::new();
        for (f, t) in steps[..n].iter().rev() {
            if rename(&at(dir, t), &at(dir, f)).is_err() {
                stranded.push((t.clone(), f.clone()));
            }
        }
        let cause = crate::tr!("{from} → {to}: {e}", "{from} → {to}: {e}");
        let mut message = cause.clone();
        if !stranded.is_empty() {
            let left: Vec<String> = stranded
                .iter()
                .map(|(now, was)| format!("{now} ({was})"))
                .collect();
            message.push_str(&crate::tr!(
                " · 되돌리지 못함: {}",
                " · could not put back: {}",
                left.join(", ")
            ));
        }
        return Err(BatchError {
            cause,
            message,
            rolled_back: stranded.is_empty(),
            stranded,
            moved: Vec::new(),
        });
    }
    Ok(())
}

/// Longest part of the parked name kept in its temporary name (bytes).
const TEMP_KEEP: usize = 120;

/// A name in the same folder for `orig` while it waits: it holds the original
/// name, so whoever finds it after a crash knows what to rename it back to.
/// Unlikely to exist; if it does, the rename that wants it fails instead of
/// replacing.
fn temp_name(orig: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let mut keep = orig.len().min(TEMP_KEEP);
    while !orig.is_char_boundary(keep) {
        keep -= 1;
    }
    format!(
        ".hdir-rename-{}.{}-{nanos}-{}.tmp",
        &orig[..keep],
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

/// Rename the `(old, new)` pairs in `dir` on the real filesystem; never
/// replaces anything.
pub fn apply(dir: &Path, pairs: &[(String, String)], fold_case: bool) -> Result<(), BatchError> {
    let steps = order_steps(pairs, fold_case, &mut temp_name).map_err(|message| BatchError {
        cause: message.clone(),
        message,
        rolled_back: true,
        stranded: Vec::new(),
        moved: Vec::new(),
    })?;
    apply_steps(dir, &steps, &crate::fs_ops::rename_noreplace_or_recase).map_err(|mut e| {
        let olds = pairs.iter().map(|(old, _)| (old.clone(), old.clone()));
        let left = still_moved(olds.collect(), &e.stranded);
        e.moved = moved_paths(dir, &left);
        e
    })
}

/// `(name now, name before)` in `dir` as `(path before, path now)`.
fn moved_paths(dir: &Path, left: &[(String, String)]) -> Vec<(PathBuf, PathBuf)> {
    let paths = left.iter().map(|(n, b)| (dir.join(b), dir.join(n)));
    paths.collect()
}

/// What a file is, to tell later whether another one has its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mark {
    id: crate::permdel::FileId,
    len: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
}

impl Mark {
    /// `None`: it cannot be looked at.
    fn of(path: &Path) -> Option<Mark> {
        let meta = path.symlink_metadata().ok()?;
        Some(Mark {
            id: crate::permdel::file_id(path, false).ok()?,
            len: meta.len(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
        })
    }

    /// Is `now` surely another file? The number alone does not say so: FAT
    /// and network drives may give a file a new one. There the size and the
    /// time are the same still, as a rename changes neither. And a new file
    /// may get the number of one just deleted: it was created later.
    fn is_other(&self, now: &Mark) -> bool {
        if self.id == now.id {
            let both = self.created.zip(now.created);
            return both.is_some_and(|(then, now)| then != now);
        }
        (self.len, self.modified) != (now.len, now.modified)
    }
}

/// The renamed files by their new path (see [`Mark`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks(HashMap<PathBuf, Mark>);

impl Marks {
    /// Look at what has just been renamed. Blocking.
    pub fn take(groups: &[Group]) -> Marks {
        let new = groups
            .iter()
            .flat_map(|g| g.pairs.iter().map(|(_, new)| at(&g.dir, new)));
        Marks(new.filter_map(|p| Mark::of(&p).map(|m| (p, m))).collect())
    }

    /// Does another file have the name now? Not when nothing is known.
    /// Blocking.
    pub fn other_at(&self, dir: &Path, name: &str) -> bool {
        let path = at(dir, name);
        let known = self.0.get(&path).zip(Mark::of(&path));
        known.is_some_and(|(then, now)| then.is_other(&now))
    }
}

/// The renames in one of many folders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub dir: PathBuf,
    /// `(old, new)` names.
    pub pairs: Vec<(String, String)>,
}

impl Group {
    /// The `(old, new)` paths.
    pub fn paths(&self) -> impl Iterator<Item = (PathBuf, PathBuf)> + '_ {
        let path = |n: &String| self.dir.join(n);
        self.pairs.iter().map(move |(o, n)| (path(o), path(n)))
    }
}

/// `name` in `dir` as a message shows it: its path below `root`.
pub fn shown(root: &Path, dir: &Path, name: &str) -> String {
    let plain = crate::platform::shown_path;
    let (root, dir) = (plain(root), plain(dir));
    let dir = dir.strip_prefix(&root).unwrap_or(&dir);
    dir.join(name).to_string_lossy().into_owned()
}

/// `text` about files in `dir`, with the folder named when it is not `root`.
pub fn in_folder(root: &Path, dir: &Path, text: &str) -> String {
    match shown(root, dir, "") {
        d if d.is_empty() => text.to_string(),
        d => format!("{d}: {text}"),
    }
}

/// [`apply`] with the case rule given; tests put a failing one in its place.
pub type ApplyFn<'a> = &'a dyn Fn(&Path, &[(String, String)]) -> Result<(), BatchError>;

/// Rename in every folder of `groups`, or in none: when one fails, the folders
/// done before it are put back. No group may lie inside an item that another
/// one renames ([`Problem::Nested`]). Messages name files below `root`.
pub fn apply_groups(root: &Path, groups: &[Group], run: ApplyFn) -> Result<(), BatchError> {
    for (n, g) in groups.iter().enumerate() {
        let Err(e) = run(&g.dir, &g.pairs) else {
            continue;
        };
        let place = |dir: &Path, left: Vec<(String, String)>| -> Vec<(String, String)> {
            left.iter()
                .map(|(now, was)| (shown(root, dir, now), shown(root, dir, was)))
                .collect()
        };
        // by file, not by step: a parked file has two
        let olds = g.pairs.iter().map(|(old, _)| (old.clone(), old.clone()));
        let mut stranded = place(&g.dir, still_moved(olds.collect(), &e.stranded));
        let mut moved = e.moved;
        for g in groups[..n].iter().rev() {
            let left = put_back(g, run);
            moved.extend(moved_paths(&g.dir, &left));
            stranded.extend(place(&g.dir, left));
        }
        let cause = in_folder(root, &g.dir, &e.cause);
        let mut message = cause.clone();
        if !stranded.is_empty() {
            let left: Vec<String> = stranded.iter().map(|(n, w)| format!("{n} ({w})")).collect();
            message.push_str(&crate::tr!(
                " · 되돌리지 못함: {}",
                " · could not put back: {}",
                left.join(", ")
            ));
        }
        return Err(BatchError {
            cause,
            message,
            rolled_back: stranded.is_empty(),
            stranded,
            moved,
        });
    }
    Ok(())
}

/// Take back what was done in `g`; what stays under another name is returned
/// as `(name now, name before)`.
fn put_back(g: &Group, run: ApplyFn) -> Vec<(String, String)> {
    let swap = |(old, new): &(String, String)| (new.clone(), old.clone());
    let mut left: Vec<(String, String)> = g.pairs.iter().map(swap).collect();
    match run(&g.dir, &left) {
        Ok(()) => return Vec::new(),
        Err(e) if !e.rolled_back => return still_moved(left, &e.stranded),
        Err(_) => {}
    }
    // not all at once: one by one, as long as one of them frees a name
    let mut stuck = Vec::new();
    loop {
        let before = left.len();
        left.retain(|p| match run(&g.dir, std::slice::from_ref(p)) {
            Ok(()) => false,
            Err(e) if e.rolled_back => true,
            Err(e) => {
                stuck.extend(still_moved(vec![p.clone()], &e.stranded));
                false
            }
        });
        if left.is_empty() || left.len() == before {
            stuck.extend(left);
            return stuck;
        }
    }
}

/// Where the files of `pairs` (`(name now, name before)`) are after a rename
/// back that left some `stranded` on the way, as pairs of the same kind. A
/// file that did get its old name is not one of them.
pub fn still_moved(
    pairs: Vec<(String, String)>,
    stranded: &[(String, String)],
) -> Vec<(String, String)> {
    // the steps that stayed, in the order they were made (the list is from the
    // last one back): a parked file has two, `new -> tmp -> old`
    let place = |name: String| {
        let steps = stranded.iter().rev();
        steps.fold(name, |at, (now, was)| match *was == at {
            true => now.clone(),
            false => at,
        })
    };
    pairs
        .into_iter()
        .map(|(now, before)| (place(now), before))
        .filter(|(now, before)| now != before)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::fs;
    use tempfile::tempdir;

    fn file(n: &str) -> Item {
        Item {
            name: n.into(),
            is_dir: false,
        }
    }

    fn dir(n: &str) -> Item {
        Item {
            name: n.into(),
            is_dir: true,
        }
    }

    /// Rules that behave the same on every host.
    fn rules() -> Rules {
        Rules {
            fold_case: false,
            windows: false,
            ..Rules::default()
        }
    }

    fn news(items: &[Item], r: &Rules) -> Vec<String> {
        plan(items, r, &[])
            .rows
            .into_iter()
            .map(|r| r.new)
            .collect()
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    // ---- split / template ----

    #[test]
    fn split_name_handles_dotfiles_and_multiple_dots() {
        assert_eq!(split_name("a.txt", false), ("a", "txt"));
        assert_eq!(split_name("a.tar.gz", false), ("a.tar", "gz"));
        assert_eq!(split_name(".bashrc", false), (".bashrc", ""));
        assert_eq!(split_name(".a.b", false), (".a", "b"));
        assert_eq!(split_name("README", false), ("README", ""));
        assert_eq!(split_name("a.", false), ("a.", ""));
        assert_eq!(split_name("v1.2", true), ("v1.2", ""));
        assert_eq!(split_name("보고서 최종.hwp", false), ("보고서 최종", "hwp"));
    }

    #[test]
    fn expand_fills_name_extension_and_counter() {
        assert_eq!(expand("[N].[E]", "a", "txt", "1"), "a.txt");
        assert_eq!(expand("img_[C].[E]", "a", "png", "007"), "img_007.png");
        assert_eq!(expand("[N]-[N]", "ab", "", "1"), "ab-ab");
        assert_eq!(expand("x[Q]y[", "a", "b", "1"), "x[Q]y[");
    }

    #[test]
    fn expand_drops_the_dot_before_an_empty_extension() {
        assert_eq!(expand("[N].[E]", "README", "", "1"), "README");
        assert_eq!(expand("[N]_[C].[E]", "README", "", "2"), "README_2");
        assert_eq!(expand("[N].[E]", "a.", "", "1"), "a.");
        assert_eq!(expand("[N][E]", "a", "", "1"), "a");
    }

    #[test]
    fn expand_takes_characters_of_the_name() {
        assert_eq!(expand("[N1-3]", "abcdef", "", "1"), "abc");
        assert_eq!(expand("[N2-]", "abcdef", "", "1"), "bcdef");
        assert_eq!(expand("[N-2]", "abcdef", "", "1"), "ab");
        assert_eq!(expand("[N3]", "abcdef", "", "1"), "c");
        assert_eq!(expand("[N4-99]", "abcdef", "", "1"), "def");
        assert_eq!(expand("[N9-12]", "abc", "", "1"), "");
        assert_eq!(expand("[N1-2]", "보고서 최종", "", "1"), "보고");
    }

    #[test]
    fn the_default_template_keeps_every_name() {
        let names = [
            "a.txt",
            "a.",
            ".bashrc",
            "a..b",
            ".a.b",
            "README",
            "보고서 최종.hwp",
            "it's.txt",
            "a.tar.gz",
        ];
        let items: Vec<Item> = names.iter().map(|n| file(n)).collect();
        assert_eq!(news(&items, &rules()), names);
        let dirs: Vec<Item> = ["v1.2", ".git", "a."].iter().map(|n| dir(n)).collect();
        assert_eq!(news(&dirs, &rules()), ["v1.2", ".git", "a."]);
    }

    #[test]
    fn counter_uses_start_step_and_digits() {
        let items = [file("a.txt"), file("b.txt"), file("c.txt")];
        let r = Rules {
            template: "[C].[E]".into(),
            start: 5,
            step: 10,
            digits: 3,
            ..rules()
        };
        assert_eq!(news(&items, &r), ["005.txt", "015.txt", "025.txt"]);
        let r = Rules {
            template: "[C]".into(),
            start: 2,
            step: -1,
            digits: 1,
            ..rules()
        };
        assert_eq!(news(&items, &r), ["2", "1", "0"]);
    }

    #[test]
    fn counter_is_safe_with_huge_numbers() {
        let items = [file("a"), file("b")];
        let r = Rules {
            template: "[C]".into(),
            start: i64::MAX,
            step: i64::MAX,
            digits: 999_999_999,
            ..rules()
        };
        let p = plan(&items, &r, &[]);
        assert_eq!(p.rows.len(), 2);
        assert!(p.rows[0].new.len() <= MAX_DIGITS + 1);
    }

    #[test]
    fn names_with_spaces_and_korean_expand() {
        let items = [file("여행 사진.jpg"), file("my file.jpg")];
        let r = Rules {
            template: "[N] ([C]).[E]".into(),
            ..rules()
        };
        assert_eq!(news(&items, &r), ["여행 사진 (1).jpg", "my file (2).jpg"]);
    }

    // ---- find / replace ----

    #[test]
    fn plain_find_replace_runs_on_the_template_result() {
        let items = [file("a b c.txt")];
        let r = Rules {
            find: " ".into(),
            replace: "_".into(),
            ..rules()
        };
        assert_eq!(news(&items, &r), ["a_b_c.txt"]);
        let r = Rules {
            template: "[N]x.[E]".into(),
            find: "x.".into(),
            replace: "-".into(),
            ..rules()
        };
        assert_eq!(news(&items, &r), ["a b c-txt"]);
    }

    #[test]
    fn plain_replace_does_not_expand_dollar_and_empty_find_is_a_noop() {
        let items = [file("ab.txt")];
        for ignore_case in [false, true] {
            let r = Rules {
                find: "a".into(),
                replace: "$1".into(),
                ignore_case,
                ..rules()
            };
            assert_eq!(news(&items, &r), ["$1b.txt"], "ignore_case={ignore_case}");
        }
        for regex in [false, true] {
            let r = Rules {
                find: String::new(),
                replace: "X".into(),
                regex,
                ..rules()
            };
            assert_eq!(news(&items, &r), ["ab.txt"], "regex={regex}");
        }
    }

    #[test]
    fn plain_find_can_ignore_case() {
        let items = [file("Foo FOO foo.txt")];
        let r = Rules {
            find: "foo".into(),
            replace: "x".into(),
            ignore_case: true,
            ..rules()
        };
        assert_eq!(news(&items, &r), ["x x x.txt"]);
        let r = Rules {
            ignore_case: false,
            ..r
        };
        assert_eq!(news(&items, &r), ["Foo FOO x.txt"]);
    }

    #[test]
    fn regex_replace_with_groups() {
        let items = [file("IMG_2024-05-01.jpg"), file("사진 12.png")];
        let r = Rules {
            find: r"(\d+)-(\d+)-(\d+)".into(),
            replace: "${3}.${2}.${1}".into(),
            regex: true,
            ..rules()
        };
        assert_eq!(news(&items, &r), ["IMG_01.05.2024.jpg", "사진 12.png"]);
        let r = Rules {
            find: r"^(.*?) (\d+)".into(),
            replace: "$2 $1".into(),
            regex: true,
            ..rules()
        };
        assert_eq!(news(&items[1..], &r), ["12 사진.png"]);
    }

    #[test]
    fn regex_can_ignore_case_and_a_bad_one_blocks() {
        let items = [file("ABC.txt")];
        let r = Rules {
            find: "b".into(),
            replace: "x".into(),
            regex: true,
            ignore_case: true,
            ..rules()
        };
        assert_eq!(news(&items, &r), ["AxC.txt"]);
        let r = Rules {
            find: "(".into(),
            regex: true,
            ..rules()
        };
        let p = plan(&items, &r, &[]);
        assert!(p.error.is_some() && p.blocked() && !p.ready());
        assert_eq!(p.rows[0].new, "ABC.txt");
    }

    // ---- problems ----

    fn problems(items: &[Item], r: &Rules, existing: &[&str]) -> Vec<Option<Problem>> {
        let existing: Vec<OsString> = existing.iter().map(OsString::from).collect();
        plan(items, r, &existing)
            .rows
            .into_iter()
            .map(|r| r.problem)
            .collect()
    }

    fn with_template(t: &str) -> Rules {
        Rules {
            template: t.into(),
            ..rules()
        }
    }

    #[test]
    fn empty_dot_and_separator_names_are_problems() {
        let items = [file("a.txt")];
        let one = |t: &str| problems(&items, &with_template(t), &[]);
        assert_eq!(one(""), [Some(Problem::Empty)]);
        assert_eq!(one("."), [Some(Problem::Dot)]);
        assert_eq!(one(".."), [Some(Problem::Dot)]);
        assert_eq!(one("x/[N]"), [Some(Problem::Separator)]);
        assert_eq!(one("a\0b"), [Some(Problem::Invalid)]);
        assert_eq!(one(&"x".repeat(300)), [Some(Problem::TooLong)]);
    }

    #[test]
    fn the_length_limit_counts_utf16_units_on_windows_and_bytes_elsewhere() {
        let items = [file("a.txt")];
        let korean = "가".repeat(200); // 600 bytes, 200 units
        let t = with_template(&korean);
        assert_eq!(problems(&items, &t, &[]), [Some(Problem::TooLong)]);
        let w = Rules { windows: true, ..t };
        assert_eq!(problems(&items, &w, &[]), [None]);
        let long = Rules {
            windows: true,
            ..with_template(&"x".repeat(256))
        };
        assert_eq!(problems(&items, &long, &[]), [Some(Problem::TooLong)]);
    }

    #[test]
    fn backslash_is_a_separator_only_with_windows_rules() {
        let items = [file("a.txt")];
        let t = with_template("x\\y");
        assert_eq!(problems(&items, &t, &[]), [None]);
        let w = Rules { windows: true, ..t };
        assert_eq!(problems(&items, &w, &[]), [Some(Problem::Separator)]);
    }

    #[test]
    fn windows_rules_reject_unusable_names() {
        let items = [file("a.txt")];
        for t in ["con", "a:b", "a?", "x ", "x.", "nul.txt"] {
            let r = Rules {
                windows: true,
                ..with_template(t)
            };
            assert_eq!(problems(&items, &r, &[]), [Some(Problem::Invalid)], "{t}");
            assert_eq!(problems(&items, &with_template(t), &[]), [None], "{t}");
        }
    }

    #[test]
    fn two_items_with_one_new_name_are_duplicates() {
        let items = [file("a.txt"), file("b.txt"), file("c.txt")];
        let p = problems(&items, &with_template("same.[E]"), &[]);
        assert_eq!(p, [Some(Problem::Duplicate); 3]);
    }

    #[test]
    fn an_unchanged_item_keeps_its_name_so_another_cannot_take_it() {
        let items = [file("a.txt"), file("b.txt")];
        let p = plan(&items, &with_template("a.txt"), &[]);
        assert!(!p.rows[0].changed());
        assert_eq!(p.rows[1].problem, Some(Problem::Duplicate));
    }

    #[test]
    fn duplicates_fold_case_only_where_the_filesystem_does() {
        let items = [file("a"), file("b")];
        let r = Rules {
            find: "a".into(),
            replace: "B".into(),
            ..with_template("[N]")
        };
        // a -> B, b stays: distinct when case matters, one name when folded
        assert_eq!(problems(&items, &r, &[]), [None, None]);
        let folded = Rules {
            fold_case: true,
            ..r
        };
        assert_eq!(
            problems(&items, &folded, &[]),
            [Some(Problem::Duplicate), None]
        );
    }

    #[test]
    fn a_name_taken_outside_the_set_is_a_problem() {
        let items = [file("a.txt")];
        assert_eq!(
            problems(&items, &with_template("b.txt"), &["a.txt", "b.txt", "z"]),
            [Some(Problem::Exists)]
        );
        // a name inside the set is not "existing": it is a duplicate or free
        let items = [file("a"), file("b")];
        let r = Rules {
            find: "a".into(),
            replace: "b".into(),
            ..with_template("[N]")
        };
        assert_eq!(
            problems(&items, &r, &["a", "b"]),
            [Some(Problem::Duplicate), None]
        );
        let r = Rules {
            template: "[N]x".into(),
            ..rules()
        };
        assert_eq!(problems(&items, &r, &["a", "b"]), [None, None]);
    }

    #[test]
    fn existing_names_fold_case_when_the_filesystem_does() {
        let items = [file("a.txt")];
        let r = with_template("B.txt");
        assert_eq!(problems(&items, &r, &["a.txt", "b.txt"]), [None]);
        let r = Rules {
            fold_case: true,
            ..r
        };
        assert_eq!(
            problems(&items, &r, &["a.txt", "b.txt"]),
            [Some(Problem::Exists)]
        );
    }

    #[test]
    fn a_case_only_change_of_the_item_itself_is_fine() {
        let items = [file("a.txt")];
        let r = Rules {
            fold_case: true,
            ..with_template("A.txt")
        };
        assert_eq!(problems(&items, &r, &["a.txt"]), [None]);
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_not_utf8_blocks() {
        use std::os::unix::ffi::OsStringExt;
        let items = [Item {
            name: OsString::from_vec(vec![b'a', 0xff]),
            is_dir: false,
        }];
        let p = plan(&items, &rules(), &[]);
        assert_eq!(p.rows[0].problem, Some(Problem::NonUtf8));
        assert!(p.blocked());
    }

    #[test]
    fn plan_reports_changes_and_readiness() {
        let items = [file("a.txt"), file("b.txt")];
        let p = plan(&items, &rules(), &[]);
        assert_eq!((p.changes(), p.ready(), p.blocked()), (0, false, false));
        let r = Rules {
            find: "a".into(),
            replace: "z".into(),
            ..rules()
        };
        let p = plan(&items, &r, &[]);
        assert_eq!((p.changes(), p.ready()), (1, true));
        assert_eq!(p.pairs(), pairs(&[("a.txt", "z.txt")]));
        assert!(!p.rows[1].changed());
    }

    // ---- ordering ----

    /// Plays `steps` on a set of names; every step must move an existing name
    /// to a free one (same key rules as the filesystem). Returns the sorted
    /// names left.
    fn play(start: &[&str], steps: &[(String, String)], fold: bool) -> Vec<String> {
        let key = |s: &str| {
            if fold {
                s.to_lowercase()
            } else {
                s.to_string()
            }
        };
        let mut names: Vec<String> = start.iter().map(|s| s.to_string()).collect();
        for (f, t) in steps {
            let at = names
                .iter()
                .position(|n| n == f)
                .unwrap_or_else(|| panic!("{f} is not there"));
            names.remove(at);
            assert!(
                !names.iter().any(|n| key(n) == key(t)),
                "{t} is taken when {f} moves"
            );
            names.push(t.clone());
        }
        names.sort();
        names
    }

    fn counter_tmp() -> impl FnMut(&str) -> String {
        let mut n = 0;
        move |_| {
            n += 1;
            format!(".tmp{n}")
        }
    }

    #[test]
    fn independent_renames_stay_direct() {
        let p = pairs(&[("a", "x"), ("b", "y")]);
        assert_eq!(order_steps(&p, false, &mut counter_tmp()).unwrap(), p);
    }

    #[test]
    fn a_chain_frees_the_end_first() {
        let p = pairs(&[("a", "b"), ("b", "c")]);
        let s = order_steps(&p, false, &mut counter_tmp()).unwrap();
        assert_eq!(s, pairs(&[("b", "c"), ("a", "b")]));
        assert_eq!(play(&["a", "b"], &s, false), ["b", "c"]);
    }

    #[test]
    fn a_swap_goes_through_one_temp_name() {
        let p = pairs(&[("a", "b"), ("b", "a")]);
        let s = order_steps(&p, false, &mut counter_tmp()).unwrap();
        assert_eq!(s.len(), 3);
        assert_eq!(play(&["a", "b"], &s, false), ["a", "b"]);
        assert!(s.iter().any(|(_, t)| t == ".tmp1"));
    }

    #[test]
    fn a_cycle_of_three_and_a_tail_are_ordered() {
        let p = pairs(&[("a", "b"), ("b", "c"), ("c", "a"), ("d", "e"), ("e", "f")]);
        let s = order_steps(&p, false, &mut counter_tmp()).unwrap();
        assert_eq!(
            play(&["a", "b", "c", "d", "e"], &s, false),
            ["a", "b", "c", "e", "f"]
        );
        // exactly one name was parked for the cycle
        assert_eq!(s.len(), p.len() + 1);
    }

    #[test]
    fn a_long_shift_by_one_is_ordered_in_linear_time() {
        // 3000 files renumbered up by one: f1 -> f2, f2 -> f3, ...
        let n = 3000;
        let names: Vec<String> = (1..=n).map(|i| format!("f{i}")).collect();
        let p: Vec<(String, String)> = (1..=n)
            .map(|i| (format!("f{i}"), format!("f{}", i + 1)))
            .collect();
        for fold in [false, true] {
            let s = order_steps(&p, fold, &mut counter_tmp()).unwrap();
            assert_eq!(s.len(), n, "a chain needs no temp name");
            assert_eq!(s[0], ("f3000".to_string(), "f3001".to_string()));
            let refs: Vec<&str> = names.iter().map(String::as_str).collect();
            let end = play(&refs, &s, fold);
            assert_eq!(end.len(), n);
            assert!(end.contains(&"f3001".to_string()) && !end.contains(&"f1".to_string()));
        }
        // and a long cycle needs exactly one
        let cyc: Vec<(String, String)> = (0..n)
            .map(|i| (format!("f{i}"), format!("f{}", (i + 1) % n)))
            .collect();
        let s = order_steps(&cyc, false, &mut counter_tmp()).unwrap();
        assert_eq!(s.len(), n + 1);
    }

    #[test]
    fn the_temp_name_gets_the_name_being_parked() {
        let mut seen = Vec::new();
        let mut tmp = |o: &str| {
            seen.push(o.to_string());
            format!(".t{}", seen.len())
        };
        let p = pairs(&[("a b", "c"), ("c", "a b")]);
        order_steps(&p, false, &mut tmp).unwrap();
        assert_eq!(seen, ["a b"]);
    }

    #[test]
    fn a_temp_name_on_disk_says_where_the_file_came_from() {
        let a = temp_name("보고서 최종.txt");
        let b = temp_name("보고서 최종.txt");
        assert!(a.starts_with(".hdir-rename-보고서 최종.txt."), "{a}");
        assert!(a.ends_with(".tmp"), "{a}");
        assert_ne!(a, b, "unique");
        // a very long name is cut on a character boundary and still fits
        let long = "가".repeat(100); // 300 bytes
        let t = temp_name(&long);
        assert!(t.len() <= NAME_MAX, "{}", t.len());
        assert!(t.starts_with(".hdir-rename-가가가") && t.ends_with(".tmp"));
        assert!(!t.contains('\u{fffd}'));
    }

    #[test]
    fn a_swap_leaves_the_parked_file_findable_when_the_rest_fails() {
        let t = tempdir().unwrap();
        write(t.path(), "a", "A");
        write(t.path(), "b", "B");
        // the step that puts the parked name back fails and so does its rollback
        let steps = order_steps(&pairs(&[("a", "b"), ("b", "a")]), false, &mut temp_name).unwrap();
        let rename = |f: &Path, to: &Path| -> io::Result<()> {
            if base(to) == "a" {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            fs::rename(f, to)
        };
        let e = apply_steps(t.path(), &steps, &rename).unwrap_err();
        assert!(!e.rolled_back);
        let left = listing(t.path());
        assert!(
            left.iter().any(|n| n.starts_with(".hdir-rename-a.")),
            "{left:?}"
        );
        assert!(e.message.contains(".hdir-rename-a."), "{}", e.message);
    }

    #[test]
    fn two_pairs_with_one_target_are_refused_not_looped() {
        let p = pairs(&[("a", "x"), ("b", "x")]);
        assert!(order_steps(&p, false, &mut counter_tmp()).is_err());
        // folded: X and x are the same name
        let p = pairs(&[("a", "x"), ("b", "X")]);
        assert!(order_steps(&p, true, &mut counter_tmp()).is_err());
        assert!(order_steps(&p, false, &mut counter_tmp()).is_ok());
        let t = tempdir().unwrap();
        write(t.path(), "a", "A");
        write(t.path(), "b", "B");
        let e = apply(t.path(), &pairs(&[("a", "x"), ("b", "x")]), false).unwrap_err();
        assert!(e.rolled_back);
        assert_eq!(listing(t.path()), ["a", "b"], "nothing ran");
    }

    #[test]
    fn find_matches_a_decomposed_name_typed_composed_and_the_other_way() {
        use unicode_normalization::UnicodeNormalization;
        let nfd: String = "한글 파일.txt".nfd().collect();
        assert_ne!(nfd, "한글 파일.txt");
        let items = [file(&nfd), file("그대로.txt")];
        for regex in [false, true] {
            let r = Rules {
                find: "한글".into(),
                replace: "x".into(),
                regex,
                ..rules()
            };
            let p = plan(&items, &r, &[]);
            assert_eq!(p.rows[0].new, "x 파일.txt", "regex={regex}");
            assert!(!p.rows[1].changed());
        }
        // typed decomposed, name composed
        let r = Rules {
            find: "한글".nfd().collect(),
            replace: "x".into(),
            ..rules()
        };
        assert_eq!(news(&[file("한글 파일.txt")], &r), ["x 파일.txt"]);
        // no match: the decomposed name is not renamed to its composed form
        let r = Rules {
            find: "zzz".into(),
            replace: "x".into(),
            ..rules()
        };
        assert!(!plan(&items, &r, &[]).rows[0].changed());
        assert!(!plan(&items, &rules(), &[]).rows[0].changed());
    }

    #[test]
    fn a_case_only_change_is_parked_on_a_folding_filesystem() {
        let p = pairs(&[("a.txt", "A.txt")]);
        let s = order_steps(&p, true, &mut counter_tmp()).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(play(&["a.txt"], &s, true), ["A.txt"]);
        // where case matters it is one plain rename
        assert_eq!(order_steps(&p, false, &mut counter_tmp()).unwrap(), p);
    }

    #[test]
    fn a_swap_that_differs_by_case_only_is_ordered_when_folding() {
        let p = pairs(&[("a", "B"), ("b", "A")]);
        let s = order_steps(&p, true, &mut counter_tmp()).unwrap();
        assert_eq!(play(&["a", "b"], &s, true), ["A", "B"]);
    }

    #[test]
    fn korean_and_spaced_names_order_like_any_other() {
        let p = pairs(&[("가 나", "다 라"), ("다 라", "가 나")]);
        let s = order_steps(&p, false, &mut counter_tmp()).unwrap();
        assert_eq!(play(&["가 나", "다 라"], &s, false), ["가 나", "다 라"]);
    }

    // ---- engine ----

    fn write(d: &Path, name: &str, body: &str) {
        fs::write(d.join(name), body).unwrap();
    }

    fn read(d: &Path, name: &str) -> String {
        fs::read_to_string(d.join(name)).unwrap()
    }

    fn listing(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn apply_renames_a_simple_batch() {
        let t = tempdir().unwrap();
        write(t.path(), "a.txt", "A");
        write(t.path(), "b c.txt", "B");
        fs::create_dir(t.path().join("폴더")).unwrap();
        apply(
            t.path(),
            &pairs(&[
                ("a.txt", "x.txt"),
                ("b c.txt", "y z.txt"),
                ("폴더", "새 폴더"),
            ]),
            false,
        )
        .unwrap();
        let mut want = vec!["x.txt".to_string(), "y z.txt".into(), "새 폴더".into()];
        want.sort();
        assert_eq!(listing(t.path()), want);
        assert_eq!(read(t.path(), "x.txt"), "A");
        assert_eq!(read(t.path(), "y z.txt"), "B");
    }

    #[test]
    fn apply_swaps_two_files() {
        let t = tempdir().unwrap();
        write(t.path(), "a", "A");
        write(t.path(), "b", "B");
        apply(t.path(), &pairs(&[("a", "b"), ("b", "a")]), false).unwrap();
        assert_eq!(read(t.path(), "a"), "B");
        assert_eq!(read(t.path(), "b"), "A");
        assert_eq!(listing(t.path()), ["a", "b"], "no temp name is left");
    }

    #[test]
    fn apply_rotates_a_cycle_of_three() {
        let t = tempdir().unwrap();
        for (n, b) in [("a", "A"), ("b", "B"), ("c", "C")] {
            write(t.path(), n, b);
        }
        apply(
            t.path(),
            &pairs(&[("a", "b"), ("b", "c"), ("c", "a")]),
            false,
        )
        .unwrap();
        assert_eq!(read(t.path(), "b"), "A");
        assert_eq!(read(t.path(), "c"), "B");
        assert_eq!(read(t.path(), "a"), "C");
        assert_eq!(listing(t.path()), ["a", "b", "c"]);
    }

    #[test]
    fn apply_never_replaces_a_name_the_listing_did_not_show() {
        let t = tempdir().unwrap();
        write(t.path(), "a", "A");
        write(t.path(), "b", "B");
        write(t.path(), ".hidden", "H");
        let e = apply(t.path(), &pairs(&[("a", "a2"), ("b", ".hidden")]), false).unwrap_err();
        assert!(e.rolled_back, "{e:?}");
        assert_eq!(listing(t.path()), [".hidden", "a", "b"]);
        assert_eq!(read(t.path(), ".hidden"), "H");
        assert_eq!(read(t.path(), "a"), "A");
    }

    fn base(p: &Path) -> String {
        p.file_name().unwrap().to_string_lossy().into_owned()
    }

    #[test]
    fn a_failure_midway_rolls_everything_back() {
        let t = tempdir().unwrap();
        for n in ["a", "b", "c"] {
            write(t.path(), n, n);
        }
        let log = RefCell::new(Vec::new());
        let rename = |f: &Path, to: &Path| -> io::Result<()> {
            log.borrow_mut().push((base(f), base(to)));
            if base(to) == "z" {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            fs::rename(f, to)
        };
        let steps = pairs(&[("a", "x"), ("b", "y"), ("c", "z")]);
        let e = apply_steps(t.path(), &steps, &rename).unwrap_err();
        assert!(e.rolled_back && e.stranded.is_empty());
        assert!(e.message.contains('z'), "{}", e.message);
        assert_eq!(listing(t.path()), ["a", "b", "c"]);
        assert_eq!(read(t.path(), "a"), "a");
        // the two done steps were undone, last first
        let log = log.into_inner();
        assert_eq!(&log[3..], &pairs(&[("y", "b"), ("x", "a")])[..]);
    }

    #[test]
    fn a_failed_rollback_names_what_is_left() {
        let t = tempdir().unwrap();
        for n in ["a", "b"] {
            write(t.path(), n, n);
        }
        let rename = |f: &Path, to: &Path| -> io::Result<()> {
            // the forward step b->y fails, and so does putting x back
            if base(to) == "y" || base(to) == "a" {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            fs::rename(f, to)
        };
        let e = apply_steps(t.path(), &pairs(&[("a", "x"), ("b", "y")]), &rename).unwrap_err();
        assert!(!e.rolled_back);
        assert_eq!(e.stranded, pairs(&[("x", "a")]));
        assert!(e.message.contains('x'), "{}", e.message);
        assert!(
            e.cause.contains('y') && !e.cause.contains("x (a)"),
            "the bare step error: {}",
            e.cause
        );
        assert_eq!(listing(t.path()), ["b", "x"]);
    }

    #[test]
    fn apply_with_a_folding_filesystem_still_swaps_and_changes_case() {
        let t = tempdir().unwrap();
        write(t.path(), "a.txt", "A");
        write(t.path(), "b", "B");
        write(t.path(), "c", "C");
        apply(
            t.path(),
            &pairs(&[("a.txt", "A.txt"), ("b", "c"), ("c", "b")]),
            true,
        )
        .unwrap();
        assert_eq!(read(t.path(), "A.txt"), "A");
        assert_eq!(read(t.path(), "b"), "C");
        assert_eq!(read(t.path(), "c"), "B");
        assert_eq!(listing(t.path()), ["A.txt", "b", "c"]);
    }

    #[test]
    fn alias202_a_batch_renames_the_listed_name_not_its_look_alike() {
        let d = crate::testutil::AliasDir::look_alikes();
        let pairs = vec![
            ("a.txt.".to_string(), "b.txt".to_string()),
            ("a.txt ".to_string(), "c.txt".to_string()),
        ];
        apply(d.root(), &pairs, false).unwrap();
        assert_eq!(d.read("b.txt").as_deref(), Some("A-dot"));
        assert_eq!(d.read("c.txt").as_deref(), Some("A-space"));
        assert_eq!(d.read("a.txt").as_deref(), Some("A"));
        assert!(!d.exists("a.txt.") && !d.exists("a.txt "));
    }

    #[test]
    fn a_name_is_only_taken_within_its_own_folder() {
        let items = [file("a.txt"), file("a.txt"), file("b.txt")];
        let rules = Rules {
            template: "n.[E]".into(),
            ..rules()
        };
        let set = |n: &[&str]| n.iter().map(|n| n.to_string()).collect::<HashSet<_>>();
        let folders = [set(&["a.txt", "n.txt"]), set(&["a.txt"])];
        let p = plan_in(&items, &[0, 1, 1], &rules, &folders);
        let problems: Vec<_> = p.rows.iter().map(|r| r.problem).collect();
        let dup = Some(Problem::Duplicate);
        assert_eq!(problems, [Some(Problem::Exists), dup, dup]);
        let p = plan_in(&items[..2], &[1, 0], &rules, &folders);
        assert_eq!(p.rows[0].problem, None);
        assert_eq!(p.rows[1].problem, Some(Problem::Exists));
    }

    /// Folders `x` and `y`; `x` swaps two names, `y` renames `a` to `b`.
    fn two_folders() -> (tempfile::TempDir, Vec<Group>) {
        let t = tempdir().unwrap();
        for f in ["x/a", "x/b", "y/a"] {
            let f = t.path().join(f);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(&f, f.strip_prefix(t.path()).unwrap().to_str().unwrap()).unwrap();
        }
        let group = |d: &str, p: &[(&str, &str)]| Group {
            dir: t.path().join(d),
            pairs: pairs(p),
        };
        let groups = vec![
            group("x", &[("a", "b"), ("b", "a")]),
            group("y", &[("a", "b")]),
        ];
        (t, groups)
    }

    fn real(dir: &Path, p: &[(String, String)]) -> Result<(), BatchError> {
        apply(dir, p, false)
    }

    #[test]
    fn a_failure_in_a_later_folder_puts_the_earlier_ones_back() {
        let (t, groups) = two_folders();
        fs::write(t.path().join("y/b"), "taken").unwrap();
        let e = apply_groups(t.path(), &groups, &real).unwrap_err();
        assert!(e.rolled_back && e.stranded.is_empty(), "{e:?}");
        assert!(e.message.contains('y'), "the folder is named: {e:?}");
        let text = |f: &str| fs::read_to_string(t.path().join(f)).unwrap();
        assert!(text("x/a").ends_with('a') && text("x/b").ends_with('b'));
        assert_eq!(text("y/b"), "taken");
        fs::remove_file(t.path().join("y/b")).unwrap();
        apply_groups(t.path(), &groups, &real).unwrap();
        assert!(text("x/a").ends_with('b') && text("y/b").ends_with('a'));
    }

    #[test]
    fn what_cannot_be_put_back_in_an_earlier_folder_is_named_with_its_folder() {
        let (t, mut groups) = two_folders();
        groups[0].pairs = pairs(&[("a", "c"), ("b", "d")]);
        fs::write(t.path().join("y/b"), "taken").unwrap();
        let x = t.path().join("x");
        let run = |dir: &Path, p: &[(String, String)]| {
            // somebody takes the old name `a` as soon as it is free
            let r = apply(dir, p, false);
            if dir == x && r.is_ok() && x.join("c").exists() {
                fs::write(x.join("a"), "new").unwrap();
            }
            r
        };
        let e = apply_groups(t.path(), &groups, &run).unwrap_err();
        let at = |n: &str| Path::new("x").join(n).to_string_lossy().into_owned();
        assert_eq!(e.stranded, [(at("c"), at("a"))]);
        assert!(!e.rolled_back && e.message.contains(&at("c")), "{e:?}");
        assert!(x.join("b").exists() && !x.join("d").exists());
        assert_eq!(fs::read_to_string(x.join("a")).unwrap(), "new");
    }

    #[test]
    fn a_way_back_that_breaks_off_names_each_file_where_it_is() {
        // back: b -> tmp, a -> b, then `tmp -> a` failed or could not be undone
        let back = || pairs(&[("b", "a"), ("a", "b"), ("d", "c")]);
        // the parked file got to its old name and stayed: it is not named,
        // nor is there anything at `tmp`
        let left = still_moved(back(), &pairs(&[("a", "tmp"), ("tmp", "b")]));
        assert_eq!(left, pairs(&[("a", "b"), ("d", "c")]));
        // the parked file is still at `tmp`
        let left = still_moved(back(), &pairs(&[("tmp", "b")]));
        assert_eq!(left, pairs(&[("tmp", "a"), ("a", "b"), ("d", "c")]));
        // a swap that is all the way back
        let steps = pairs(&[("a", "tmp"), ("b", "a"), ("tmp", "b")]);
        assert_eq!(still_moved(back(), &steps), pairs(&[("d", "c")]));
    }

    #[test]
    fn a_folder_that_is_stuck_half_way_is_told_with_its_own_names() {
        let (t, groups) = two_folders();
        fs::write(t.path().join("y/b"), "taken").unwrap();
        let calls = RefCell::new(0);
        let run = |dir: &Path, p: &[(String, String)]| {
            *calls.borrow_mut() += 1;
            match *calls.borrow() {
                // the way back in `x` (b -> a, a -> b) stops with b parked
                3 => Err(BatchError {
                    message: "no".into(),
                    cause: "no".into(),
                    rolled_back: false,
                    stranded: pairs(&[("tmp", "b")]),
                    moved: Vec::new(),
                }),
                _ => apply(dir, p, false),
            }
        };
        let e = apply_groups(t.path(), &groups, &run).unwrap_err();
        let at = |n: &str| Path::new("x").join(n).to_string_lossy().into_owned();
        assert_eq!(e.stranded, [(at("tmp"), at("a")), (at("a"), at("b"))]);
        assert!(!e.rolled_back);
        let at = |n: &str| t.path().join("x").join(n);
        assert_eq!(e.moved, [(at("a"), at("tmp")), (at("b"), at("a"))]);
    }

    // ---- HDIR-294 ----

    #[test]
    fn a_swap_stuck_at_its_end_names_each_file_once() {
        // a -> tmp, b -> a and tmp -> b stayed, and then c -> d failed
        let ps = pairs(&[("a", "b"), ("b", "a"), ("c", "d")]);
        let steps = pairs(&[("b", "tmp"), ("a", "b"), ("tmp", "a")]);
        let run = |_: &Path, _: &[(String, String)]| {
            Err(BatchError {
                message: "no".into(),
                cause: "no".into(),
                rolled_back: false,
                stranded: steps.clone(),
                moved: Vec::new(),
            })
        };
        let root = Path::new("r");
        let group = Group {
            dir: root.into(),
            pairs: ps,
        };
        let e = apply_groups(root, &[group], &run).unwrap_err();
        assert_eq!(e.stranded, pairs(&[("b", "a"), ("a", "b")]));
        assert!(!e.message.contains("tmp"), "{}", e.message);
    }

    #[test]
    fn another_file_is_known_by_more_than_its_number() {
        let time = |s| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(s));
        let mark = |id, len, s| Mark {
            id: crate::permdel::FileId(1, id),
            len,
            modified: time(s),
            created: None,
        };
        let then = mark(7, 3, 100);
        assert!(!then.is_other(&mark(7, 9, 200)), "edited in place");
        assert!(
            !then.is_other(&mark(8, 3, 100)),
            "a drive with loose numbers"
        );
        assert!(then.is_other(&mark(8, 4, 100)));
        assert!(then.is_other(&mark(8, 3, 101)));
        // the number of a deleted file, given to a new one
        let made = |s| Mark {
            created: time(s),
            ..mark(7, 3, 100)
        };
        assert!(made(50).is_other(&made(60)));
        assert!(!made(50).is_other(&made(50)));
        assert!(!made(50).is_other(&then), "not known now");
    }
}
