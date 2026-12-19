//! hdir's own memory of the folders the user goes to: how often, and how
//! recently (a "frecency" score, the way zoxide counts), saved in
//! `visits.toml` next to `favorites.toml` (a file of its own, so a broken or
//! older-hdir-rewritten file never touches the favorites).
//!
//! Everything here is pure (time is passed in) except [`load`], [`save`] and
//! [`commit`], which are blocking file IO: run them off the UI thread.
//!
//! Rules
//! - A folder's score is its count times a factor for how long ago it was
//!   last visited: x4 within the hour, x2 within the day, x0.5 within the
//!   week, x0.25 older (zoxide's).
//! - Ageing: when the counts add up past [`AGE_LIMIT`] every count is scaled
//!   down so the total is 90 % of the limit, and what falls below 1 is
//!   dropped, so old folders fade. At most [`MAX_ENTRIES`] folders are kept
//!   (the lowest scores go first).
//! - Folders are the same when [`path_key`] says so (a trailing separator,
//!   letter case where the system ignores it, composed or decomposed Hangul
//!   on macOS); the spelling kept is the first one seen.
//! - Several hdir may run at once: each keeps its own changes since its last
//!   save ([`Change`]) and [`commit`] applies them to the file as it is then,
//!   so one instance never overwrites another's visits (a write at the very
//!   same moment can still lose one change; nothing worse).

use std::path::{Path, PathBuf};

use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

/// The most folders kept.
pub const MAX_ENTRIES: usize = 1000;

/// When the counts add up to more than this they are aged.
pub const AGE_LIMIT: f64 = 3000.0;

/// The biggest `visits.toml` that is read (a bigger file is not ours).
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

pub fn visits_file(dir: &Path) -> PathBuf {
    dir.join("visits.toml")
}

/// How paths are compared on this system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rules {
    /// `\` and `/` both separate; `\\?\` is the same as nothing.
    pub windows: bool,
    /// Letter case does not tell two folders apart (Windows, macOS: the
    /// usual setup; a case-sensitive volume on macOS is the rare miss).
    pub fold_case: bool,
    /// Composed and decomposed forms of a name are the same folder.
    pub compose: bool,
}

impl Rules {
    pub fn host() -> Rules {
        Rules {
            windows: cfg!(windows),
            fold_case: cfg!(any(windows, target_os = "macos")),
            compose: cfg!(target_os = "macos"),
        }
    }
}

/// What two spellings of one folder have in common. No file IO: no
/// `canonicalize` (a dead mount would hang the UI thread), so a symlink and
/// its target stay two folders.
pub fn path_key_with(path: &Path, rules: Rules) -> String {
    let mut s = path.to_string_lossy().into_owned();
    if rules.windows {
        s = s.replace('/', "\\");
        if let Some(rest) = s.strip_prefix("\\\\?\\UNC\\") {
            s = format!("\\\\{rest}");
        } else if let Some(rest) = s.strip_prefix("\\\\?\\") {
            s = rest.to_string();
        }
    }
    let is_sep = |c: char| c == '/' || (rules.windows && c == '\\');
    let trimmed = s.trim_end_matches(is_sep);
    let mut out = if trimmed.is_empty() {
        // only separators: the root
        s.chars().next().map(String::from).unwrap_or_default()
    } else {
        trimmed.to_string()
    };
    if rules.windows {
        let b = out.as_bytes();
        if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            out.push('\\'); // the drive's root, not "the current folder of C:"
        }
    }
    if rules.compose {
        out = out.nfc().collect();
    }
    if rules.fold_case {
        out = out.to_lowercase();
    }
    out
}

pub fn path_key(path: &Path) -> String {
    path_key_with(path, Rules::host())
}

const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
const WEEK: u64 = 7 * DAY;

/// One folder's record.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub count: f64,
    /// Unix seconds of the last visit.
    pub last: u64,
    key: String,
}

impl Entry {
    /// The score now: the count times the recency factor.
    pub fn score(&self, now: u64) -> f64 {
        let age = now.saturating_sub(self.last);
        let factor = if age < HOUR {
            4.0
        } else if age < DAY {
            2.0
        } else if age < WEEK {
            0.5
        } else {
            0.25
        };
        self.count * factor
    }
}

/// What one hdir did since it last saved.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Visit {
        path: PathBuf,
        at: u64,
    },
    /// The user took the folder out of the history.
    Forget(PathBuf),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frecency {
    entries: Vec<Entry>,
}

impl Frecency {
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn position(&self, key: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.key == key)
    }

    /// Count a visit at `now` (unix seconds).
    pub fn visit(&mut self, path: &Path, now: u64) {
        let key = path_key(path);
        match self.position(&key) {
            Some(i) => {
                let e = &mut self.entries[i];
                e.count += 1.0;
                e.last = e.last.max(now);
            }
            None => self.entries.push(Entry {
                path: path.to_path_buf(),
                count: 1.0,
                last: now,
                key,
            }),
        }
        self.age();
        if self.entries.len() > MAX_ENTRIES {
            self.entries.sort_by(|a, b| {
                b.score(now)
                    .total_cmp(&a.score(now))
                    .then(b.last.cmp(&a.last))
            });
            self.entries.truncate(MAX_ENTRIES);
        }
    }

    /// zoxide's ageing: past the limit every count shrinks so the total is
    /// 90 % of it, and what falls under 1 goes.
    fn age(&mut self) {
        let total: f64 = self.entries.iter().map(|e| e.count).sum();
        if total <= AGE_LIMIT {
            return;
        }
        let factor = 0.9 * AGE_LIMIT / total;
        for e in &mut self.entries {
            e.count *= factor;
        }
        self.entries.retain(|e| e.count >= 1.0);
    }

    /// Take a folder out; `false` when it was not there.
    pub fn forget(&mut self, path: &Path) -> bool {
        match self.position(&path_key(path)) {
            Some(i) => {
                self.entries.remove(i);
                true
            }
            None => false,
        }
    }

    pub fn apply(&mut self, changes: &[Change]) {
        for c in changes {
            match c {
                Change::Visit { path, at } => self.visit(path, *at),
                Change::Forget(path) => {
                    self.forget(path);
                }
            }
        }
    }

    /// The highest score now (0 with no entries).
    pub fn top_score(&self, now: u64) -> f64 {
        self.entries
            .iter()
            .map(|e| e.score(now))
            .fold(0.0, f64::max)
    }

    /// A row read from the file: the same folder twice keeps the larger.
    fn insert_row(&mut self, path: PathBuf, count: f64, last: u64) {
        let key = path_key(&path);
        match self.position(&key) {
            Some(i) => {
                let e = &mut self.entries[i];
                e.count = e.count.max(count);
                e.last = e.last.max(last);
            }
            None => self.entries.push(Entry {
                path,
                count,
                last,
                key,
            }),
        }
    }
}

/// What reading `visits.toml` gave.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub db: Frecency,
    /// The file exists but could not be read or parsed: it is kept aside
    /// before the next save replaces it.
    pub broken: bool,
}

/// Rows are read leniently (a row of the wrong shape is skipped, not the
/// file); only text that is not TOML, or a `dirs` that is not a list of
/// tables, is broken.
#[derive(Deserialize, Default)]
#[serde(default)]
struct File {
    dirs: Vec<Row>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Row {
    path: Option<toml::Value>,
    count: Option<toml::Value>,
    last: Option<toml::Value>,
}

pub fn parse(text: &str) -> Loaded {
    let Ok(file) = toml::from_str::<File>(text) else {
        return Loaded {
            db: Frecency::default(),
            broken: true,
        };
    };
    let mut db = Frecency::default();
    for row in file.dirs.into_iter().take(MAX_ENTRIES) {
        let Some(path) = row.path.as_ref().and_then(toml::Value::as_str) else {
            continue;
        };
        let count = match &row.count {
            None => 1.0,
            Some(toml::Value::Float(f)) => *f,
            Some(toml::Value::Integer(i)) => *i as f64,
            Some(_) => continue,
        };
        if !count.is_finite() || count <= 0.0 {
            continue;
        }
        let last = row
            .last
            .as_ref()
            .and_then(toml::Value::as_integer)
            .map_or(0, |v| u64::try_from(v).unwrap_or(0));
        db.insert_row(PathBuf::from(path), count, last);
    }
    Loaded { db, broken: false }
}

/// The file text. Folders whose path is not valid UTF-8 are left out (TOML
/// cannot hold them); the number left out comes second.
pub fn to_toml(db: &Frecency) -> (String, usize) {
    let mut out = String::from(
        "# hdir folder visits: what the folder jump (Alt+Z) ranks by. Safe to delete.\n",
    );
    let mut skipped = 0;
    for e in &db.entries {
        let Some(path) = e.path.to_str() else {
            skipped += 1;
            continue;
        };
        let count = (e.count * 1000.0).round() / 1000.0;
        out.push_str(&format!(
            "\n[[dirs]]\npath = {}\ncount = {count:?}\nlast = {}\n",
            toml::Value::String(path.to_string()),
            e.last
        ));
    }
    (out, skipped)
}

/// Read `<dir>/visits.toml`; no file is an empty history.
pub fn load(dir: &Path) -> Loaded {
    let file = visits_file(dir);
    let broken = Loaded {
        db: Frecency::default(),
        broken: true,
    };
    match std::fs::metadata(&file) {
        Ok(m) if m.len() > MAX_FILE_BYTES => return broken,
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Loaded::default(),
        Err(_) => return broken,
    }
    match std::fs::read(&file).map(String::from_utf8) {
        Ok(Ok(text)) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded::default(),
        _ => broken,
    }
}

/// Write the history atomically (a temporary file, then a rename: two
/// running hdir never leave a half-written file). `Ok(n)`: `n` folders were
/// left out (see [`to_toml`]). Blocking.
pub fn save(dir: &Path, db: &Frecency) -> Result<usize, String> {
    let (text, skipped) = to_toml(db);
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    crate::config::write_atomic(&visits_file(dir), &text)?;
    Ok(skipped)
}

/// Apply `changes` to what is in the file now and write it back: the way an
/// hdir saves, so that others' visits stay. A file that cannot be read is
/// copied to `visits.toml.bak` (never over an older copy) first; when that
/// copy cannot be made nothing is written. Blocking.
pub fn commit(dir: &Path, changes: &[Change]) -> Result<Frecency, String> {
    let loaded = load(dir);
    if loaded.broken {
        crate::places::backup_named(dir, "visits.toml")?;
    }
    let mut db = loaded.db;
    db.apply(changes);
    save(dir, &db)?;
    Ok(db)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_700_000_000;
    const HOUR: u64 = 3600;
    const DAY: u64 = 24 * HOUR;

    const UNIX: Rules = Rules {
        windows: false,
        fold_case: false,
        compose: false,
    };
    const WIN: Rules = Rules {
        windows: true,
        fold_case: true,
        compose: false,
    };
    const MAC: Rules = Rules {
        windows: false,
        fold_case: true,
        compose: true,
    };

    fn key(p: &str, r: Rules) -> String {
        path_key_with(Path::new(p), r)
    }

    fn at(db: &Frecency, p: &str) -> Option<Entry> {
        let k = path_key(Path::new(p));
        db.entries().iter().find(|e| e.key == k).cloned()
    }

    #[test]
    fn frecency_a_trailing_separator_is_the_same_folder_and_the_root_stays() {
        assert_eq!(key("/a/b/", UNIX), key("/a/b", UNIX));
        assert_eq!(key("/a/b//", UNIX), key("/a/b", UNIX));
        assert_eq!(key("/", UNIX), "/");
        assert_ne!(key("/a/b", UNIX), key("/a/c", UNIX));
        assert_eq!(key("/한글 폴더/it's/", UNIX), "/한글 폴더/it's");
    }

    #[test]
    fn frecency_case_counts_only_where_the_system_ignores_it() {
        assert_ne!(key("/Work/Src", UNIX), key("/work/src", UNIX));
        assert_eq!(key("/Work/Src", MAC), key("/work/src", MAC));
        assert_eq!(key("C:\\Work\\Src", WIN), key("c:\\work\\SRC", WIN));
    }

    #[test]
    fn frecency_windows_paths_share_one_key_across_separators_and_verbatim_prefix() {
        assert_eq!(key("C:/a/b", WIN), key("C:\\a\\b\\", WIN));
        assert_eq!(key("\\\\?\\C:\\a\\b", WIN), key("C:\\a\\b", WIN));
        assert_eq!(key("C:\\", WIN), key("c:", WIN).replace('/', "\\"));
        assert!(key("C:\\", WIN).ends_with('\\'), "{}", key("C:\\", WIN));
        assert_eq!(
            key("\\\\srv\\share\\x\\", WIN),
            key("\\\\SRV\\share\\x", WIN)
        );
        assert_ne!(key("C:\\a", WIN), key("C:\\b", WIN));
    }

    #[test]
    fn frecency_hangul_composed_and_decomposed_are_one_folder_on_a_composing_system() {
        let nfc = "/자료/월간";
        let nfd: String = nfc.nfd().collect();
        assert_ne!(nfc, nfd);
        assert_eq!(key(nfc, MAC), key(&nfd, MAC));
        assert_ne!(key(nfc, UNIX), key(&nfd, UNIX), "Linux keeps them apart");
    }

    #[test]
    fn frecency_a_visit_counts_one_and_scores_by_how_recent_it_was() {
        let mut db = Frecency::default();
        db.visit(Path::new("/a"), T0);
        let e = at(&db, "/a").unwrap();
        assert_eq!((e.count, e.last), (1.0, T0));
        assert_eq!(e.score(T0 + 10), 4.0);
        assert_eq!(e.score(T0 + HOUR), 2.0, "an hour old is a day old");
        assert_eq!(e.score(T0 + DAY), 0.5);
        assert_eq!(e.score(T0 + 7 * DAY), 0.25);
        assert_eq!(e.score(T0 - 5), 4.0, "a clock that went back is not older");
        db.visit(Path::new("/a/"), T0 + 5);
        assert_eq!(db.len(), 1, "same folder");
        let e = at(&db, "/a").unwrap();
        assert_eq!((e.count, e.last), (2.0, T0 + 5));
        assert_eq!(e.path, Path::new("/a"), "the first spelling is kept");
    }

    #[test]
    fn frecency_often_beats_once_and_recent_beats_old_at_the_same_count() {
        let mut db = Frecency::default();
        for _ in 0..5 {
            db.visit(Path::new("/often"), T0 - 30 * DAY);
        }
        db.visit(Path::new("/once"), T0);
        let now = T0 + 60;
        let often = at(&db, "/often").unwrap().score(now);
        let once = at(&db, "/once").unwrap().score(now);
        assert!(often > 1.0 && once > often, "{often} {once}");
        let mut db = Frecency::default();
        db.visit(Path::new("/old"), T0 - 30 * DAY);
        db.visit(Path::new("/new"), T0);
        assert!(at(&db, "/new").unwrap().score(now) > at(&db, "/old").unwrap().score(now));
        assert_eq!(db.top_score(now), at(&db, "/new").unwrap().score(now));
        assert_eq!(Frecency::default().top_score(now), 0.0);
    }

    #[test]
    fn frecency_old_folders_fade_when_the_counts_pass_the_limit() {
        let mut db = Frecency::default();
        db.visit(Path::new("/once"), T0);
        for i in 0..(AGE_LIMIT as usize + 50) {
            db.visit(Path::new("/busy"), T0 + i as u64);
        }
        let total: f64 = db.entries().iter().map(|e| e.count).sum();
        assert!(total <= AGE_LIMIT, "{total}");
        assert!(at(&db, "/once").is_none(), "a count below 1 is dropped");
        assert!(at(&db, "/busy").unwrap().count > AGE_LIMIT * 0.8);
    }

    #[test]
    fn frecency_the_history_is_bounded_and_keeps_the_best() {
        let mut db = Frecency::default();
        for _ in 0..4 {
            db.visit(Path::new("/keep"), T0);
        }
        for i in 0..MAX_ENTRIES + 200 {
            db.visit(&PathBuf::from(format!("/d{i}")), T0 + i as u64);
        }
        assert_eq!(db.len(), MAX_ENTRIES);
        assert!(at(&db, "/keep").is_some(), "a hot folder survives");
        let last = MAX_ENTRIES + 199;
        assert!(
            at(&db, &format!("/d{last}")).is_some(),
            "the newest is kept"
        );
        assert!(at(&db, "/d0").is_none(), "the weakest went");
    }

    #[test]
    fn frecency_forget_removes_only_that_folder() {
        let mut db = Frecency::default();
        db.visit(Path::new("/a"), T0);
        db.visit(Path::new("/b"), T0);
        assert!(db.forget(Path::new("/a/")));
        assert!(!db.forget(Path::new("/a")));
        assert_eq!(db.len(), 1);
        assert!(at(&db, "/b").is_some());
    }

    #[test]
    fn frecency_changes_apply_in_order() {
        let mut db = Frecency::default();
        db.apply(&[
            Change::Visit {
                path: "/a".into(),
                at: T0,
            },
            Change::Forget("/a".into()),
            Change::Visit {
                path: "/a".into(),
                at: T0 + 9,
            },
        ]);
        let e = at(&db, "/a").unwrap();
        assert_eq!((e.count, e.last), (1.0, T0 + 9), "forgotten, then new");
    }

    #[test]
    fn frecency_the_file_round_trips_odd_names() {
        let mut db = Frecency::default();
        let names = ["/a b", "/한글/폴더", "/it's \"q\"", "/x\ny", "/back\\slash"];
        for (i, n) in names.iter().enumerate() {
            for _ in 0..=i {
                db.visit(Path::new(n), T0 + i as u64);
            }
        }
        let (text, skipped) = to_toml(&db);
        assert_eq!(skipped, 0);
        let back = parse(&text);
        assert!(!back.broken);
        assert_eq!(back.db, db);
    }

    #[test]
    fn frecency_an_old_or_odd_file_loads_what_it_can() {
        // no file text at all, unknown fields, an integer count, a bad row
        let l = parse("");
        assert!(!l.broken && l.db.is_empty());
        let l = parse(
            "future = 1\n[[dirs]]\npath = \"/a\"\ncount = 3\nlast = 100\nextra = true\n\
             [[dirs]]\ncount = 2\n[[dirs]]\npath = \"/b\"\ncount = -4\nlast = 5\n\
             [[dirs]]\npath = \"/c\"\n",
        );
        assert!(!l.broken);
        let e = at(&l.db, "/a").unwrap();
        assert_eq!((e.count, e.last), (3.0, 100));
        assert!(at(&l.db, "/b").is_none(), "a negative count is no visit");
        let c = at(&l.db, "/c").unwrap();
        assert_eq!(c.count, 1.0, "a missing count is one");
        assert_eq!(l.db.len(), 2, "the row without a path is skipped");
    }

    #[test]
    fn frecency_a_file_that_is_not_toml_is_broken_not_empty_by_accident() {
        let l = parse("[[dirs]\npath = ");
        assert!(l.broken);
        assert!(l.db.is_empty());
        assert!(parse("dirs = 5\n").broken, "wrong type is broken too");
    }

    #[test]
    fn frecency_only_the_first_rows_up_to_the_cap_are_read() {
        // hdir writes at most MAX_ENTRIES rows: more is not its file, and
        // reading them one by one would take quadratic time
        let mut text = String::new();
        for i in 0..MAX_ENTRIES + 300 {
            text.push_str(&format!(
                "[[dirs]]\npath = \"/d{i}\"\ncount = {}\nlast = {T0}\n",
                1 + i % 7
            ));
        }
        text.push_str("[[dirs]]\npath = \"/late\"\ncount = 500\nlast = 1\n");
        let l = parse(&text);
        assert_eq!(l.db.len(), MAX_ENTRIES);
        assert!(at(&l.db, "/late").is_none());
        assert!(at(&l.db, "/d0").is_some());
        assert!(at(&l.db, &format!("/d{}", MAX_ENTRIES - 1)).is_some());
        assert!(at(&l.db, &format!("/d{MAX_ENTRIES}")).is_none());
    }

    #[test]
    fn frecency_save_and_load_use_visits_toml_and_leave_the_favorites_alone() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("favorites.toml"), "paths = [\"/fav\"]\n").unwrap();
        let mut db = Frecency::default();
        db.visit(Path::new("/한글 폴더"), T0);
        assert_eq!(save(t.path(), &db), Ok(0));
        assert!(visits_file(t.path()).is_file());
        assert_eq!(load(t.path()).db, db);
        assert_eq!(
            std::fs::read_to_string(t.path().join("favorites.toml")).unwrap(),
            "paths = [\"/fav\"]\n"
        );
        // nothing there: empty, not broken
        let other = tempfile::tempdir().unwrap();
        assert_eq!(load(other.path()), Loaded::default());
    }

    #[test]
    fn frecency_non_utf8_folders_are_left_out_of_the_file_not_the_whole_save() {
        // only a unix name can be invalid UTF-8
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut db = Frecency::default();
            db.visit(Path::new("/ok"), T0);
            db.visit(Path::new(std::ffi::OsStr::from_bytes(b"/bad\xff")), T0);
            let (text, skipped) = to_toml(&db);
            assert_eq!(skipped, 1);
            assert_eq!(parse(&text).db.len(), 1);
        }
    }

    #[test]
    fn frecency_two_instances_each_keep_what_the_other_saved() {
        let t = tempfile::tempdir().unwrap();
        let a = [Change::Visit {
            path: "/from/a".into(),
            at: T0,
        }];
        let b = [
            Change::Visit {
                path: "/from/b".into(),
                at: T0 + 1,
            },
            Change::Visit {
                path: "/from/b".into(),
                at: T0 + 2,
            },
        ];
        commit(t.path(), &a).unwrap();
        let after_b = commit(t.path(), &b).unwrap();
        assert_eq!(after_b.len(), 2);
        let on_disk = load(t.path()).db;
        assert_eq!(on_disk, after_b);
        assert_eq!(at(&on_disk, "/from/a").unwrap().count, 1.0);
        assert_eq!(at(&on_disk, "/from/b").unwrap().count, 2.0);
        // a removal reaches the file too
        commit(t.path(), &[Change::Forget("/from/a".into())]).unwrap();
        assert!(at(&load(t.path()).db, "/from/a").is_none());
        assert!(at(&load(t.path()).db, "/from/b").is_some());
    }

    #[test]
    fn frecency_a_broken_file_is_kept_aside_and_never_overwritten_blindly() {
        let t = tempfile::tempdir().unwrap();
        let file = visits_file(t.path());
        std::fs::write(&file, "this = is = not toml").unwrap();
        std::fs::write(t.path().join("favorites.toml"), "paths = [\"/f\"]\n").unwrap();
        let ch = [Change::Visit {
            path: "/a".into(),
            at: T0,
        }];
        commit(t.path(), &ch).unwrap();
        assert_eq!(
            std::fs::read_to_string(t.path().join("visits.toml.bak")).unwrap(),
            "this = is = not toml"
        );
        assert!(!load(t.path()).broken && load(t.path()).db.len() == 1);
        // a second broken file does not replace the first copy
        std::fs::write(&file, "again [ broken").unwrap();
        commit(t.path(), &ch).unwrap();
        assert_eq!(
            std::fs::read_to_string(t.path().join("visits.toml.bak")).unwrap(),
            "this = is = not toml"
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("visits.toml.bak.1")).unwrap(),
            "again [ broken"
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("favorites.toml")).unwrap(),
            "paths = [\"/f\"]\n"
        );
    }

    #[test]
    fn frecency_commit_creates_the_config_folder() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("new/hdir");
        let ch = [Change::Visit {
            path: "/a".into(),
            at: T0,
        }];
        assert_eq!(commit(&dir, &ch).unwrap().len(), 1);
        assert!(visits_file(&dir).is_file());
    }
}
