//! File search under a folder (Alt+F7): names by pattern, optionally the
//! text inside files. Pure of the app: [`run`] walks a root on the parallel
//! walker ([`crate::pwalk`], at most [`crate::pwalk::MAX_THREADS`] threads),
//! checks the cancel flag as it goes and hands every hit to a sink as soon as
//! it is found, so it runs on a worker and is tested on temp trees. Hits come
//! in no fixed order: [`sort_hits`] gives the order of a depth-first walk
//! with names sorted in each folder.

use crate::cloud::{Asks, Refused};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::pattern::Matcher;

/// Hits kept at most; the walk stops there.
pub const MAX_RESULTS: usize = 5000;
/// Matching lines kept of one file; more are counted in [`Summary::trimmed`].
pub const PER_FILE: usize = 100;
/// Files larger than this are not read for text (counted as skipped).
pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// How the text is read: as a regular expression or as plain text, and
/// whether case matters. Both off: plain text, case-blind (as before).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub regex: bool,
    pub case: bool,
}

#[derive(Debug, Clone)]
pub struct Query {
    pub name: Matcher,
    /// Text to find inside files (see `flags`); `None`: names only.
    pub text: Option<String>,
    pub show_hidden: bool,
    pub flags: Flags,
}

/// The text to find, ready to match a line.
#[derive(Debug, Clone)]
pub enum Needle {
    /// Plain text, case-blind: the needle folded by [`fold_chars`].
    Folded(Vec<char>),
    /// A regular expression (plain text is escaped into one).
    Re(regex::Regex),
}

impl Needle {
    /// The needle for `text`; an error says why a regular expression is not
    /// one.
    pub fn compile(text: &str, regex: bool, case: bool) -> Result<Needle, String> {
        let text = compose(text);
        if !regex && !case {
            return Ok(Needle::Folded(fold_chars(&text).0));
        }
        let src = if regex {
            text.into_owned()
        } else {
            regex::escape(&text)
        };
        regex::RegexBuilder::new(&src)
            .case_insensitive(!case)
            // the crate's default, said here: a huge pattern is an error
            .size_limit(10 << 20)
            .build()
            .map(Needle::Re)
            .map_err(|e| e.to_string())
    }

    /// The char column of the first match in `line` (a line as
    /// [`line_text`] gives it).
    pub(crate) fn first(&self, line: &str) -> Option<usize> {
        match self {
            Needle::Folded(n) => {
                let (folded, from) = fold_chars(line);
                find_chars(&folded, n, 0).map(|at| from[at])
            }
            Needle::Re(r) => r.find(line).map(|m| line[..m.start()].chars().count()),
        }
    }

    /// Every match in `text` as `(start, end)` char positions, left to right
    /// and not overlapping; an empty match marks nothing.
    pub fn spans(&self, text: &str) -> Vec<(usize, usize)> {
        match self {
            Needle::Folded(n) => {
                let (folded, from) = fold_chars(text);
                let mut out = Vec::new();
                let mut at = 0;
                while let Some(found) = find_chars(&folded, n, at) {
                    out.push((from[found], from[found + n.len() - 1] + 1));
                    at = found + n.len();
                }
                out
            }
            Needle::Re(r) => r
                .find_iter(text)
                .filter(|m| !m.is_empty())
                .map(|m| {
                    let start = text[..m.start()].chars().count();
                    (start, start + m.as_str().chars().count())
                })
                .collect(),
        }
    }
}

/// `s` composed (NFC), so that Hangul written as jamo (as a Mac may) is the
/// Hangul typed.
fn compose(s: &str) -> std::borrow::Cow<'_, str> {
    use unicode_normalization::UnicodeNormalization;
    if s.is_ascii() {
        std::borrow::Cow::Borrowed(s)
    } else {
        std::borrow::Cow::Owned(s.nfc().collect())
    }
}

/// `text` lowercased char by char (a final sigma as any sigma), with the
/// char of `text` each folded char came from: one fold for finding a line
/// and for marking it, so that what is found is what is marked.
fn fold_chars(text: &str) -> (Vec<char>, Vec<usize>) {
    let mut folded = Vec::with_capacity(text.len());
    let mut from = Vec::with_capacity(text.len());
    for (i, c) in text.chars().enumerate() {
        for l in c.to_lowercase() {
            folded.push(if l == 'ς' { 'σ' } else { l });
            from.push(i);
        }
    }
    (folded, from)
}

/// Where `needle` is in `hay` at or after `from`; an empty needle is nowhere.
fn find_chars(hay: &[char], needle: &[char], from: usize) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&at| hay[at..at + needle.len()] == *needle)
}

/// A line as read (`\n` or `\r\n` at its end, maybe) as it is matched and
/// shown: without the line break, so that a regex `$` is its end, and
/// composed.
pub(crate) fn line_text(chunk: &[u8]) -> String {
    let body = chunk.strip_suffix(b"\n").unwrap_or(chunk);
    let body = body.strip_suffix(b"\r").unwrap_or(body);
    compose(&String::from_utf8_lossy(body)).into_owned()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hit {
    /// Path below the search root.
    pub rel: PathBuf,
    pub is_dir: bool,
    /// First matching line (1-based) and its trimmed text.
    pub line: Option<(usize, String)>,
    /// Size in bytes of a file as the walker found it (the link itself for a
    /// link); `None` for a folder and for what could not be read. For show
    /// only: nothing acts on it (a panel fed with hits re-reads every entry).
    pub size: Option<u64>,
    /// Modification time, same rules (a folder has one).
    pub modified: Option<std::time::SystemTime>,
    /// Where the text matched in the snippet of `line`: `(start, end)` char
    /// positions, for show.
    pub spans: Vec<(usize, usize)>,
}

/// Size and modification time of `path` itself: one lstat, never following a
/// link (its target may be remote or offline) and never opening the file.
/// A folder has no size here (the list says `[ SubDir ]`). `(None, None)`
/// when it cannot be read: the hit is still a hit.
fn stat_of(path: &Path, is_dir: bool) -> Stat {
    stat_with(path, is_dir, &crate::cloud::listed_away)
}

type Stat = (Option<u64>, Option<std::time::SystemTime>);

/// [`stat_of`] with what the listing tells of a marked entry given.
fn stat_with(
    path: &Path,
    is_dir: bool,
    listed: &dyn Fn(&Path) -> Option<crate::cloud::ListedEntry>,
) -> Stat {
    // a marked entry: the look below could download it
    if let Some(e) = listed(path) {
        return ((!is_dir).then_some(e.size), e.modified);
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) => ((!is_dir).then_some(m.len()), m.modified().ok()),
        Err(_) => (None, None),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub found: usize,
    /// Stopped at [`MAX_RESULTS`].
    pub capped: bool,
    pub cancelled: bool,
    /// Folders and files that could not be read, and files too big to read.
    pub skipped: usize,
    /// Files with more than [`PER_FILE`] matching lines (the rest not shown).
    pub trimmed: usize,
    /// Files whose text was not searched and folders not looked into: not
    /// downloaded.
    pub not_downloaded: usize,
    /// Hidden ones an index knew and that are not shown.
    pub hidden: usize,
    /// The index that was asked knows only the folders it is set to.
    pub indexed_only: bool,
    /// The age in days of the index that was asked, when it is known.
    pub index_days: u64,
    /// Everything runs and could not answer (to the end): another index was
    /// asked.
    pub everything_silent: bool,
}

/// Longest stretch of a line read at once; a longer line is read in parts
/// (a match across a part boundary is not seen).
const MAX_CHUNK: u64 = 64 * 1024;
/// A file is binary when a NUL shows in its first bytes.
const SNIFF: usize = 8192;
/// Longest snippet kept for a content hit, in chars.
const SNIPPET: usize = 200;

/// The device a folder lives on (None where there is no such thing).
#[cfg(unix)]
pub(crate) fn device_of(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.dev())
}

#[cfg(not(unix))]
pub(crate) fn device_of(_path: &Path) -> Option<u64> {
    None
}

pub(crate) fn is_hidden(entry: &std::fs::DirEntry, name: &str) -> bool {
    name.starts_with('.')
        || (cfg!(windows)
            && entry
                .metadata()
                .is_ok_and(|m| crate::panel::is_hidden(name, &m)))
}

/// A one-line excerpt of `text` (tabs as spaces) around char column `col`.
pub(crate) fn snippet(text: &str, col: usize) -> String {
    let chars: Vec<char> = text
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect();
    let start = col.min(chars.len()).saturating_sub(SNIPPET / 5);
    let end = (start + SNIPPET).min(chars.len());
    let body: String = chars[start..end].iter().collect();
    let body = body.trim();
    if start > 0 {
        format!("…{body}")
    } else {
        body.to_string()
    }
}

/// A matching line: its number (1-based), its snippet and the spans in it.
type LineHit = (usize, String, Vec<(usize, usize)>);

enum Scan {
    /// The matching lines (at most [`PER_FILE`]), and whether there were more.
    Hits(Vec<LineHit>, bool),
    Miss,
    /// The stop flag was seen.
    Stopped,
    /// Could not be read, or is too big to read.
    Skipped,
    /// Reading it would download it.
    Away,
}

/// The lines of `path` that `needle` matches.
fn scan(
    path: &Path,
    needle: &Needle,
    asks: &Asks,
    stop: &dyn Fn() -> bool,
    mask_env: bool,
) -> Scan {
    use std::io::{BufRead, BufReader, Read};
    // a file swapped for a FIFO since it was listed does not hold the open
    let file = match crate::cloud::open_here(path, asks) {
        Ok((_, m)) if m.len() > MAX_FILE_BYTES => return Scan::Skipped,
        Ok((file, _)) => file,
        Err(Refused::NotDownloaded) => return Scan::Away,
        // not a regular file after all: never read it
        Err(Refused::NotRegular) => return Scan::Miss,
        Err(Refused::Io(_)) => return Scan::Skipped,
    };
    let mut masker = (mask_env && crate::env_guard::is_secret_env_resolved(path))
        .then(|| crate::envfile::LineMasker::new(false));
    let mut reader = BufReader::with_capacity(MAX_CHUNK as usize, file);
    match reader.fill_buf() {
        Ok(head) if head[..head.len().min(SNIFF)].contains(&0) => return Scan::Miss,
        Ok(_) => {}
        Err(_) => return Scan::Skipped,
    }
    let (mut line, mut continued) = (0, false);
    let mut chunk = Vec::new();
    let mut hits: Vec<LineHit> = Vec::new();
    loop {
        if stop() {
            return Scan::Stopped;
        }
        chunk.clear();
        match (&mut reader).take(MAX_CHUNK).read_until(b'\n', &mut chunk) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => return Scan::Skipped,
        }
        if chunk.contains(&0) {
            // binary after all: lines found before it are dropped too
            return Scan::Miss;
        }
        let was_continued = continued;
        if !continued {
            line += 1;
        }
        continued = !chunk.ends_with(b"\n");
        // a long line read in parts is one line: its first match only (a
        // part is matched on its own, so `^` and `\b` also hold where a
        // part starts)
        if hits.last().is_some_and(|h| h.0 == line) {
            continue;
        }
        let raw_text = line_text(&chunk);
        let text = match masker.as_mut() {
            // Tail chunk of a >64 KiB line in a secret `.env`: never search or
            // re-parse it as a new assignment.
            Some(_) if was_continued => continue,
            Some(m) => m.mask_line(&raw_text),
            None => raw_text,
        };
        if let Some(col) = needle.first(&text) {
            if hits.len() == PER_FILE {
                return Scan::Hits(hits, true);
            }
            let shown = snippet(&text, col);
            let spans = needle.spans(&shown);
            hits.push((line, shown, spans));
        }
    }
    if hits.is_empty() {
        Scan::Miss
    } else {
        Scan::Hits(hits, false)
    }
}

/// Put hits in the order of a depth-first walk with names sorted in each
/// folder: path by path, component by component, a folder before what is in
/// it (`a`, `a/x`, `a-b`, `a.txt`: not as one string, where `-` and `.` come
/// before `/`).
pub fn sort_hits(hits: &mut [Hit]) {
    // the lines of one file by number
    hits.sort_by(|a, b| {
        a.rel.cmp(&b.rel).then_with(|| {
            a.line
                .as_ref()
                .map(|l| l.0)
                .cmp(&b.line.as_ref().map(|l| l.0))
        })
    });
}

/// Where hits go; false when nobody listens any more (the walk ends).
/// Called from the walker's threads, at once for each hit.
pub type Sink = Arc<dyn Fn(Hit) -> bool + Send + Sync>;

/// What a search needs of the world (tests replace it).
#[derive(Clone)]
pub struct Env {
    pub device: crate::pwalk::DeviceFn,
    /// Folders that are the same folders as others (see
    /// [`crate::tree::volume_alias`]): not entered from above.
    pub alias: crate::pwalk::AliasFn,
    /// Threads to walk with (at most [`crate::pwalk::MAX_THREADS`]).
    pub threads: usize,
    /// Files whose text is not read: reading would download them.
    pub away: crate::cloud::AwayPath,
    /// [`Env::away`], asked of the opened file.
    pub opened: crate::cloud::AwayOpened,
    /// See [`crate::pwalk::Rules::away`].
    pub folder: Option<crate::cloud::AwayEntry>,
    /// Mask secret `.env` values during content search (`mask_env` config).
    pub mask_env: bool,
}

impl Env {
    pub fn system() -> Env {
        Env {
            device: Arc::new(device_of),
            alias: Arc::new(crate::tree::volume_alias),
            threads: crate::pwalk::MAX_THREADS,
            away: Arc::new(crate::cloud::path_not_downloaded),
            opened: Arc::new(crate::cloud::is_not_downloaded),
            folder: crate::cloud::entry_rule(crate::cloud::here()),
            mask_env: true,
        }
    }
}

/// What the threads of one search share: it decides on every entry where
/// the walker finds it, and sends each hit the moment it is found.
struct Finder {
    root: PathBuf,
    name: crate::pattern::Matcher,
    /// The text to find; None: names only.
    needle: Option<Needle>,
    cancel: Arc<AtomicBool>,
    sink: Sink,
    away: crate::cloud::AwayPath,
    opened: crate::cloud::AwayOpened,
    mask_env: bool,
    /// Hits reserved (at most [`MAX_RESULTS`]).
    found: AtomicUsize,
    skipped: AtomicUsize,
    not_downloaded: AtomicUsize,
    trimmed: AtomicUsize,
    /// A hit beyond the cap was found.
    capped: AtomicBool,
    /// The sink refused a hit: nobody listens.
    gone: AtomicBool,
}

impl Finder {
    fn new(
        root: &Path,
        query: &Query,
        needle: Option<Needle>,
        cancel: Arc<AtomicBool>,
        sink: Sink,
        env: &Env,
    ) -> Finder {
        Finder {
            root: root.to_path_buf(),
            name: query.name.clone(),
            needle,
            cancel,
            sink,
            away: Arc::clone(&env.away),
            opened: Arc::clone(&env.opened),
            mask_env: env.mask_env,
            found: AtomicUsize::new(0),
            skipped: AtomicUsize::new(0),
            not_downloaded: AtomicUsize::new(0),
            trimmed: AtomicUsize::new(0),
            capped: AtomicBool::new(false),
            gone: AtomicBool::new(false),
        }
    }

    /// The search is over (or nobody wants more): a scan in a file ends too.
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
            || self.capped.load(Ordering::Relaxed)
            || self.gone.load(Ordering::Relaxed)
    }

    fn skip(&self) {
        self.skipped.fetch_add(1, Ordering::Relaxed);
    }

    /// Take one of the [`MAX_RESULTS`] places; false when all are taken.
    fn reserve(&self) -> bool {
        let mut n = self.found.load(Ordering::SeqCst);
        while n < MAX_RESULTS {
            match self
                .found
                .compare_exchange_weak(n, n + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(now) => n = now,
            }
        }
        false
    }

    /// Send a hit now. A place is reserved first, so that the cap holds
    /// exactly under any number of threads, and `capped` only says so when
    /// there was one hit more.
    fn emit(&self, path: &Path, is_dir: bool) -> crate::pwalk::Flow {
        self.emit_line(path, is_dir, None, stat_of(path, is_dir))
    }

    /// [`emit`](Self::emit) for a matching line, the file's stat read once.
    fn emit_line(
        &self,
        path: &Path,
        is_dir: bool,
        line: Option<LineHit>,
        (size, modified): (Option<u64>, Option<std::time::SystemTime>),
    ) -> crate::pwalk::Flow {
        use crate::pwalk::Flow;
        if self.stopped() {
            return Flow::Quit;
        }
        if !self.reserve() {
            self.capped.store(true, Ordering::SeqCst);
            return Flow::Quit;
        }
        let rel = path.strip_prefix(&self.root).unwrap_or(path).to_path_buf();
        let (line, spans) = match line {
            Some((n, text, spans)) => (Some((n, text)), spans),
            None => (None, Vec::new()),
        };
        let hit = Hit {
            rel,
            is_dir,
            line,
            size,
            modified,
            spans,
        };
        if (self.sink)(hit) {
            Flow::Continue
        } else {
            self.gone.store(true, Ordering::SeqCst);
            Flow::Quit
        }
    }
}

impl crate::pwalk::Visit for Finder {
    fn folder(&self, f: &crate::pwalk::Folder) -> crate::pwalk::Flow {
        use crate::pwalk::Flow;
        // a folder (or a link to one) is a hit by its name, in a name search
        if self.needle.is_none() && self.name.filters(f.name, true) {
            return match f.away {
                // what the listing told: the folder is not looked at
                Some(md) => self.emit_line(f.path, true, None, (None, md.modified().ok())),
                None => self.emit(f.path, true),
            };
        }
        Flow::Continue
    }

    fn link_named(&self, name: &str) -> bool {
        // not known yet whether it leads to a folder (a pattern ending in
        // `/` is for folders only): either may do
        match self.needle {
            None => self.name.filters(name, true) || self.name.filters(name, false),
            Some(_) => self.name.filters(name, false),
        }
    }

    fn leaf(&self, leaf: &crate::pwalk::Leaf) -> crate::pwalk::Flow {
        use crate::pwalk::{Flow, LeafKind};
        // the name first: what cannot match is never queued
        if !self.name.filters(leaf.name, false) {
            return Flow::Skip;
        }
        if self.needle.is_none() {
            // taken here: a name match needs nothing more
            return match self.emit(leaf.path, false) {
                Flow::Quit => Flow::Quit,
                _ => Flow::Skip,
            };
        }
        // only a regular file (or a link to one) is ever opened: a FIFO
        // would block, a device may act on open
        if leaf.kind != LeafKind::File {
            return Flow::Skip;
        }
        Flow::Continue
    }

    fn file(&self, path: &Path) -> crate::pwalk::Flow {
        use crate::pwalk::Flow;
        if path == self.root {
            // the walker hands a root that is no folder over as a file: it
            // is a folder that could not be read, not a hit
            self.skip();
            return Flow::Continue;
        }
        let Some(needle) = &self.needle else {
            return Flow::Continue;
        };
        let asks = Asks {
            path: &*self.away,
            opened: &*self.opened,
        };
        match scan(path, needle, &asks, &|| self.stopped(), self.mask_env) {
            Scan::Hits(lines, more) => {
                let stat = stat_of(path, false);
                for line in lines {
                    if matches!(self.emit_line(path, false, Some(line), stat), Flow::Quit) {
                        // cut by the cap, not by PER_FILE: not a trimmed one
                        return Flow::Quit;
                    }
                }
                if more {
                    self.trimmed.fetch_add(1, Ordering::Relaxed);
                }
                Flow::Continue
            }
            Scan::Miss => Flow::Continue,
            Scan::Stopped => Flow::Quit,
            Scan::Away => {
                self.not_downloaded.fetch_add(1, Ordering::Relaxed);
                Flow::Continue
            }
            Scan::Skipped => {
                self.skip();
                Flow::Continue
            }
        }
    }

    fn failed(&self) {
        self.skip();
    }

    fn not_downloaded(&self, _path: &Path) {
        self.not_downloaded.fetch_add(1, Ordering::Relaxed);
    }
}

/// Walk `root` on up to four threads, sending every hit to `sink` as it is
/// found (in no fixed order: see [`sort_hits`]). Without text a name match is
/// a hit (files and folders); with text, a file whose name matches and that
/// holds the text. Folders on another device than the root are listed but not
/// entered. Blocking until every walker thread has ended: run it on a worker
/// that nobody joins. A panic in a walker thread comes out of here.
pub fn run(root: &Path, query: &Query, cancel: &Arc<AtomicBool>, sink: Sink) -> Summary {
    run_with(root, query, cancel, sink, &Env::system())
}

/// [`run`] with the world replaceable (tests).
pub fn run_with(
    root: &Path,
    query: &Query,
    cancel: &Arc<AtomicBool>,
    sink: Sink,
    env: &Env,
) -> Summary {
    // walked from the exact spelling: every name below is read as it is
    let root = &crate::platform::walk_root(root);
    let needle = match query.text.as_deref().filter(|t| !t.is_empty()) {
        None => None,
        Some(t) => match Needle::compile(t, query.flags.regex, query.flags.case) {
            Ok(n) => Some(n),
            // checked before a search starts: nothing is found, not names
            Err(_) => return Summary::default(),
        },
    };
    let finder = Arc::new(Finder::new(
        root,
        query,
        needle,
        Arc::clone(cancel),
        sink,
        env,
    ));
    let rules = crate::pwalk::Rules {
        hidden: query.show_hidden,
        // the root's device only (empty when devices tell nothing)
        allowed: (env.device)(root).into_iter().collect(),
        device: Arc::clone(&env.device),
        alias: Arc::clone(&env.alias),
        keep: root.to_path_buf(),
        away: env.folder.clone(),
        link_away: crate::cloud::link_rule(crate::cloud::here()),
        ignore_away: None,
        cancel: Arc::clone(cancel),
        threads: env.threads,
        files: true,
    };
    let visit: Arc<dyn crate::pwalk::Visit> = Arc::clone(&finder) as Arc<dyn crate::pwalk::Visit>;
    let complete = crate::pwalk::walk(root, &rules, &visit);
    let capped = finder.capped.load(Ordering::SeqCst);
    Summary {
        found: finder.found.load(Ordering::SeqCst),
        capped,
        // cut short, and not by the cap: the user, or nobody listening
        cancelled: !complete && !capped,
        skipped: finder.skipped.load(Ordering::SeqCst),
        trimmed: finder.trimmed.load(Ordering::SeqCst),
        not_downloaded: finder.not_downloaded.load(Ordering::SeqCst),
        ..Summary::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn q(name: &str, text: Option<&str>) -> Query {
        Query {
            name: Matcher::new(name),
            text: text.map(String::from),
            show_hidden: false,
            flags: Flags::default(),
        }
    }

    fn folded(t: &str) -> Needle {
        Needle::compile(t, false, false).unwrap()
    }

    fn qf(name: &str, text: &str, regex: bool, case: bool) -> Query {
        Query {
            flags: Flags { regex, case },
            ..q(name, Some(text))
        }
    }

    fn lines_of(hits: &[Hit]) -> Vec<(String, usize)> {
        hits.iter()
            .map(|h| {
                (
                    h.rel.to_string_lossy().replace('\\', "/"),
                    h.line.as_ref().unwrap().0,
                )
            })
            .collect()
    }

    #[test]
    fn every_matching_line_of_a_file_is_a_hit_in_line_order() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a.txt"), "needle 1\nno\nNEEDLE 3\nneedle 4\n").unwrap();
        fs::write(t.path().join("b.txt"), "x\nneedle\n").unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(
            lines_of(&hits),
            [
                ("a.txt".into(), 1),
                ("a.txt".into(), 3),
                ("a.txt".into(), 4),
                ("b.txt".into(), 2)
            ]
        );
        assert_eq!(s.found, 4, "the cap counts lines");
        assert_eq!(hits[1].line.as_ref().unwrap().1, "NEEDLE 3");
        // the size and the time are the file's, on each of its lines
        assert!(
            hits.iter()
                .all(|h| h.size.is_some() && h.modified.is_some())
        );
    }

    #[test]
    fn one_file_gives_at_most_per_file_lines_and_says_so() {
        let t = tempfile::tempdir().unwrap();
        let body = "hit\n".repeat(PER_FILE + 5);
        fs::write(t.path().join("log.txt"), body).unwrap();
        fs::write(t.path().join("z.txt"), "hit\n").unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("hit")));
        assert_eq!(hits.len(), PER_FILE + 1, "the other file is still found");
        assert_eq!(s.trimmed, 1);
        assert_eq!(hits[PER_FILE - 1].line.as_ref().unwrap().0, PER_FILE);
    }

    #[test]
    fn a_regex_and_the_case_flag_choose_the_lines() {
        let t = tempfile::tempdir().unwrap();
        fs::write(
            t.path().join("m.rs"),
            "fn main() {}\nlet fnord = 1;\nFn Upper()\n// fn_x\n",
        )
        .unwrap();
        let find = |text: &str, regex: bool, case: bool| {
            let (hits, _) = search(t.path(), &qf("*", text, regex, case));
            hits.iter()
                .map(|h| h.line.as_ref().unwrap().0)
                .collect::<Vec<_>>()
        };
        assert_eq!(find(r"fn \w+\(", true, false), [1, 3], "case-blind regex");
        assert_eq!(find(r"fn \w+\(", true, true), [1], "case-sensitive regex");
        assert_eq!(find("fn", false, true), [1, 2, 4], "case-sensitive literal");
        assert_eq!(find("fn", false, false), [1, 2, 3, 4]);
        // a literal is not a regex: the dot and the brackets are text
        assert_eq!(find("main()", false, false), [1]);
        assert_eq!(find("f.", false, false), Vec::<usize>::new());
    }

    #[test]
    fn a_regex_end_anchor_matches_every_line_lf_or_crlf() {
        let t = tempfile::tempdir().unwrap();
        fs::write(
            t.path().join("i.rs"),
            "import a;\nimport b;\r\nimport c; // x\nimport d;",
        )
        .unwrap();
        let (hits, _) = search(t.path(), &qf("*", "^import .*;$", true, false));
        assert_eq!(
            lines_of(&hits).iter().map(|l| l.1).collect::<Vec<_>>(),
            [1, 2, 4]
        );
        assert_eq!(hits[1].line.as_ref().unwrap().1, "import b;", "no CR shown");
    }

    #[test]
    fn a_line_longer_than_a_chunk_keeps_its_number_and_the_next_line_its_own() {
        let t = tempfile::tempdir().unwrap();
        let long = format!("{}needle\nneedle\n", "a".repeat(MAX_CHUNK as usize + 10));
        fs::write(t.path().join("l.txt"), long).unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(
            lines_of(&hits).iter().map(|l| l.1).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(hits[0].spans.len(), 1, "marked in the part shown");
    }

    #[test]
    fn letters_that_lowercase_to_two_keep_the_match_in_the_snippet() {
        let t = tempfile::tempdir().unwrap();
        // each İ lowercases to two chars: the window must not drift past
        let line = format!("{}needle{}", "İ".repeat(120), "z".repeat(300));
        fs::write(t.path().join("i.txt"), line).unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        let snip = &hits[0].line.as_ref().unwrap().1;
        assert!(snip.contains("needle"), "{snip}");
        assert_eq!(hits[0].spans.len(), 1, "{snip}");
    }

    #[test]
    fn decomposed_hangul_and_greek_sigma_are_found_and_marked() {
        let t = tempfile::tempdir().unwrap();
        // 한글 as jamo (NFD), as a Mac writes names and some files
        fs::write(
            t.path().join("k.txt"),
            "\u{1112}\u{1161}\u{11ab}\u{1100}\u{1173}\u{11af} 끝\n",
        )
        .unwrap();
        fs::write(t.path().join("g.txt"), "ΟΔΟΣ\n").unwrap();
        fs::write(t.path().join("h.txt"), "μια οδος\n").unwrap();
        for (file, needle) in [("k.txt", "한글"), ("g.txt", "οδος"), ("h.txt", "ΟΔΟΣ")] {
            let (hits, _) = search(t.path(), &q(file, Some(needle)));
            assert_eq!(hits.len(), 1, "{file} {needle}");
            assert_eq!(
                hits[0].spans.len(),
                1,
                "{file} {needle}: {:?}",
                hits[0].line
            );
        }
        // a regex and a case-sensitive search compose the line too
        let (hits, _) = search(t.path(), &qf("k.txt", "^한글", true, true));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].spans, [(0, 2)]);
    }

    #[test]
    fn files_cut_short_by_the_result_cap_are_not_counted_as_trimmed() {
        let t = tempfile::tempdir().unwrap();
        let body = "hit\n".repeat(PER_FILE + 1);
        for i in 0..(MAX_RESULTS / PER_FILE + 10) {
            fs::write(t.path().join(format!("{i:03}.txt")), &body).unwrap();
        }
        let (hits, s) = search(t.path(), &q("*", Some("hit")));
        assert!(s.capped, "{s:?}, {} hits", hits.len());
        assert_eq!(hits.len(), MAX_RESULTS);
        // only files whose PER_FILE lines all got in are trimmed ones
        assert!(s.trimmed <= MAX_RESULTS / PER_FILE, "{}", s.trimmed);
    }

    #[test]
    fn a_bad_regex_is_an_error_before_any_walk() {
        assert!(Needle::compile("a(", true, false).is_err());
        assert!(Needle::compile("a(", false, false).is_ok(), "a literal");
        assert!(Needle::compile("[", false, true).is_ok());
    }

    #[test]
    fn the_spans_mark_every_match_in_the_shown_text() {
        let n = Needle::compile("needle", false, false).unwrap();
        assert_eq!(n.spans("the NEEDLE and needle"), [(4, 10), (15, 21)]);
        let n = Needle::compile("찾을", false, false).unwrap();
        assert_eq!(n.spans("…글자 찾을 것, 또 찾을"), [(4, 6), (12, 14)]);
        let n = Needle::compile(r"\d+", true, false).unwrap();
        assert_eq!(n.spans("a12 b3"), [(1, 3), (5, 6)]);
        let n = Needle::compile("A", false, true).unwrap();
        assert_eq!(n.spans("aAa"), [(1, 2)]);
        // an empty match marks nothing (and does not loop)
        let n = Needle::compile("x*", true, false).unwrap();
        assert_eq!(n.spans("ab"), Vec::<(usize, usize)>::new());
    }

    #[test]
    fn a_hit_carries_the_spans_of_its_snippet() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("k.txt"), "\t한글 찾을 글자 찾을\n").unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("찾을")));
        let (_, snippet) = hits[0].line.clone().unwrap();
        assert_eq!(snippet, "한글 찾을 글자 찾을");
        assert_eq!(hits[0].spans, [(3, 5), (9, 11)]);
    }

    use std::sync::{Arc, Mutex};

    /// The hits in the order they arrived, and the summary.
    fn search_arrival(root: &Path, query: &Query, env: &Env) -> (Vec<Hit>, Summary) {
        let cancel = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(Mutex::new(Vec::new()));
        let h = Arc::clone(&hits);
        let sink: Sink = Arc::new(move |hit| {
            h.lock().unwrap().push(hit);
            true
        });
        let s = run_with(root, query, &cancel, sink, env);
        let hits = hits.lock().unwrap().clone();
        (hits, s)
    }

    /// The hits in path order (they arrive in no fixed order).
    fn search(root: &Path, query: &Query) -> (Vec<Hit>, Summary) {
        let (mut hits, s) = search_arrival(root, query, &Env::system());
        sort_hits(&mut hits);
        (hits, s)
    }

    fn env(device: crate::pwalk::DeviceFn, threads: usize) -> Env {
        Env {
            device,
            alias: Arc::new(|_| false),
            threads,
            away: Arc::new(|_| false),
            opened: Arc::new(|_| false),
            folder: None,
            mask_env: true,
        }
    }

    fn rels(hits: &[Hit]) -> Vec<String> {
        hits.iter()
            .map(|h| h.rel.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    fn tree() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join("src/deep")).unwrap();
        fs::create_dir_all(r.join("한글 폴더")).unwrap();
        fs::write(r.join("a.rs"), "fn main() {}\n").unwrap();
        fs::write(r.join("src/b.rs"), "// one\n// Needle here\n").unwrap();
        fs::write(r.join("src/deep/c.md"), "no match\n").unwrap();
        fs::write(
            r.join("한글 폴더/내 파일.txt"),
            "첫 줄\n  찾을 글자 있음  \n",
        )
        .unwrap();
        fs::write(r.join("it's q.txt"), "needle\n").unwrap();
        t
    }

    #[test]
    fn name_pattern_finds_files_and_folders_at_any_depth() {
        let t = tree();
        let (hits, s) = search(t.path(), &q("*.rs", None));
        assert_eq!(rels(&hits), ["a.rs", "src/b.rs"]);
        assert_eq!(s.found, 2);
        assert!(!s.capped && !s.cancelled);
        assert!(hits.iter().all(|h| h.line.is_none() && !h.is_dir));
        // a substring pattern also matches a folder name
        let (hits, _) = search(t.path(), &q("deep", None));
        assert_eq!(rels(&hits), ["src/deep"]);
        assert!(hits[0].is_dir);
    }

    #[test]
    fn korean_and_odd_names_are_found() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("내 파일", None));
        assert_eq!(rels(&hits), ["한글 폴더/내 파일.txt"]);
        let (hits, _) = search(t.path(), &q("it's q*", None));
        assert_eq!(rels(&hits), ["it's q.txt"]);
    }

    #[test]
    fn several_patterns_separated_by_semicolons() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*.md;a.rs", None));
        assert_eq!(rels(&hits), ["a.rs", "src/deep/c.md"]);
    }

    #[test]
    fn content_search_reports_first_line_case_blind_with_trimmed_snippet() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*", Some("NEEDLE")));
        assert_eq!(rels(&hits), ["it's q.txt", "src/b.rs"]);
        assert_eq!(hits[1].line, Some((2, "// Needle here".to_string())));
        assert_eq!(hits[0].line, Some((1, "needle".to_string())));
        let (hits, _) = search(t.path(), &q("*", Some("찾을 글자")));
        assert_eq!(hits[0].line, Some((2, "찾을 글자 있음".to_string())));
    }

    #[test]
    fn content_search_only_looks_in_files_matching_the_name() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*.rs", Some("needle")));
        assert_eq!(rels(&hits), ["src/b.rs"]);
    }

    #[test]
    fn binary_files_are_skipped_for_content() {
        let t = tree();
        let mut data = b"needle".to_vec();
        data.push(0);
        data.extend_from_slice(b"needle");
        fs::write(t.path().join("bin.dat"), data).unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        assert!(!rels(&hits).contains(&"bin.dat".to_string()));
        assert_eq!(s.skipped, 0, "binary is not an error");
    }

    #[test]
    fn long_lines_and_late_matches_are_found() {
        let t = tempfile::tempdir().unwrap();
        let mut body = "x".repeat(200_000);
        body.push('\n');
        body.push_str("second needle\n");
        fs::write(t.path().join("long.txt"), body).unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(hits[0].line.as_ref().unwrap().0, 2, "line numbers hold");
        // a match in the first, very long line has a bounded snippet
        fs::write(
            t.path().join("long.txt"),
            format!("needle{}", "y".repeat(300_000)),
        )
        .unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        let snippet = &hits[0].line.as_ref().unwrap().1;
        assert!(snippet.chars().count() <= 201, "{}", snippet.len());
    }

    #[test]
    fn hidden_entries_follow_show_hidden() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(".git")).unwrap();
        fs::write(t.path().join(".git/cfg"), "needle").unwrap();
        fs::write(t.path().join(".rc"), "needle").unwrap();
        fs::write(t.path().join("vis"), "needle").unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(rels(&hits), ["vis"]);
        let mut query = q("*", Some("needle"));
        query.show_hidden = true;
        let (hits, _) = search(t.path(), &query);
        assert_eq!(rels(&hits), [".git/cfg", ".rc", "vis"]);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_folders_are_not_followed() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        fs::write(t.path().join("real/f.txt"), "needle").unwrap();
        std::os::unix::fs::symlink(t.path(), t.path().join("real/loop")).unwrap();
        std::os::unix::fs::symlink(t.path().join("real"), t.path().join("link")).unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(rels(&hits), ["real/f.txt"]);
        assert!(!s.cancelled);
        // by name the link itself is listed, not what is below it
        let (hits, _) = search(t.path(), &q("*", None));
        assert_eq!(rels(&hits), ["link", "real", "real/f.txt", "real/loop"]);
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_folders_are_counted_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("locked")).unwrap();
        fs::write(t.path().join("ok.txt"), "needle").unwrap();
        fs::set_permissions(t.path().join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        fs::set_permissions(t.path().join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(rels(&hits), ["ok.txt"]);
        if fs::read_dir(t.path().join("locked")).is_ok() {
            return; // running as root: nothing is locked
        }
        assert_eq!(s.skipped, 1);
    }

    #[test]
    fn results_are_capped() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..(MAX_RESULTS + 20) {
            fs::write(t.path().join(format!("f{i:05}")), "").unwrap();
        }
        let (hits, s) = search(t.path(), &q("*", None));
        assert_eq!(hits.len(), MAX_RESULTS);
        assert_eq!(s.found, MAX_RESULTS);
        assert!(s.capped);
    }

    #[test]
    fn cancel_stops_the_walk() {
        let t = tree();
        // one thread: hits are in a fixed order, and "no hit after the flag
        // was set" can be told
        let one = env(Arc::new(device_of), 1);
        let cancel = Arc::new(AtomicBool::new(false));
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (c, k) = (Arc::clone(&cancel), Arc::clone(&n));
        let sink: Sink = Arc::new(move |_| {
            k.fetch_add(1, Ordering::SeqCst);
            c.store(true, Ordering::Relaxed);
            true
        });
        let s = run_with(t.path(), &q("*", None), &cancel, sink, &one);
        assert_eq!(n.load(Ordering::SeqCst), 1, "no hit after the flag was set");
        assert!(s.cancelled);
        // set before the start: nothing at all
        let k = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let k2 = Arc::clone(&k);
        let sink: Sink = Arc::new(move |_| {
            k2.fetch_add(1, Ordering::SeqCst);
            true
        });
        let s = run(t.path(), &q("*", None), &cancel, sink);
        assert_eq!((k.load(Ordering::SeqCst), s.cancelled), (0, true));
    }

    #[cfg(unix)]
    #[test]
    fn fifos_are_never_opened() {
        let t = tempfile::tempdir().unwrap();
        let fifo = t.path().join("pipe.txt");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        fs::write(t.path().join("z.txt"), "needle").unwrap();
        let root = t.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(search(&root, &q("*", Some("needle"))));
        });
        let (hits, s) = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the search must not block on a FIFO");
        assert_eq!(rels(&hits), ["z.txt"]);
        assert_eq!(s.skipped, 0);
        // by name the FIFO is still listed
        let (hits, _) = search(t.path(), &q("pipe*", None));
        assert_eq!(rels(&hits), ["pipe.txt"]);
    }

    #[test]
    fn deep_trees_do_not_hold_a_directory_handle_per_level() {
        let t = tempfile::tempdir().unwrap();
        let mut p = t.path().to_path_buf();
        let mut made = 0;
        for _ in 0..400 {
            p.push("d");
            if fs::create_dir(&p).is_err() {
                break;
            }
            made += 1;
        }
        assert!(made > 300, "only {made} levels could be made");
        fs::write(p.join("deep.txt"), "needle").unwrap();
        // more levels than the default open-file limit of some systems
        let (hits, s) = search(t.path(), &q("*.txt", Some("needle")));
        assert_eq!(hits.len(), 1, "skipped {}", s.skipped);
        assert_eq!(s.skipped, 0);
    }

    #[test]
    fn content_search_skips_and_counts_what_is_not_downloaded() {
        let t = tempfile::tempdir().unwrap();
        let cloud = "클라우드 it's.txt";
        fs::write(t.path().join(cloud), "needle\n").unwrap();
        fs::write(t.path().join("here.txt"), "needle\n").unwrap();
        let away = Env {
            away: Arc::new(move |p: &Path| p.ends_with(cloud)),
            ..env(Arc::new(|_| None), 2)
        };
        let (hits, s) = search_arrival(t.path(), &q("*", Some("needle")), &away);
        assert_eq!(rels(&hits), ["here.txt"]);
        assert_eq!((s.skipped, s.not_downloaded), (0, 1));
        // a name search opens nothing: the file is found all the same
        let (hits, s) = search_arrival(t.path(), &q("*", None), &away);
        assert_eq!(hits.len(), 2);
        assert_eq!((s.skipped, s.not_downloaded), (0, 0));
    }

    #[test]
    fn a_file_that_left_since_its_path_was_asked_about_is_not_read() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("here.txt"), "needle\n").unwrap();
        fs::write(t.path().join("gone.txt"), "a needle\n").unwrap();
        let env = Env {
            opened: Arc::new(|m| m.len() == 9),
            ..env(Arc::new(|_| None), 2)
        };
        let (hits, s) = search_arrival(t.path(), &q("*", Some("needle")), &env);
        assert_eq!(rels(&hits), ["here.txt"]);
        assert_eq!((s.skipped, s.not_downloaded), (0, 1));
    }

    #[test]
    fn folders_that_are_not_downloaded_are_found_and_counted_but_not_entered() {
        let t = tempfile::tempdir().unwrap();
        for d in ["here", "한 글 it's"] {
            fs::create_dir(t.path().join(d)).unwrap();
            fs::write(t.path().join(d).join("in.txt"), "needle\n").unwrap();
        }
        let env = Env {
            folder: Some(Arc::new(|p, _| p.ends_with("한 글 it's"))),
            ..env(Arc::new(|_| None), 2)
        };
        for text in [None, Some("needle")] {
            let (mut hits, s) = search_arrival(t.path(), &q("*", text), &env);
            sort_hits(&mut hits);
            let want: &[&str] = match text {
                None => &["here", "here/in.txt", "한 글 it's"],
                Some(_) => &["here/in.txt"],
            };
            let got: Vec<String> = rels(&hits).iter().map(|r| r.replace('\\', "/")).collect();
            assert_eq!(got, want);
            assert_eq!((s.skipped, s.not_downloaded), (0, 1));
        }
    }

    #[test]
    fn other_filesystems_are_listed_but_not_entered() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("mnt")).unwrap();
        fs::create_dir(t.path().join("home")).unwrap();
        fs::write(t.path().join("mnt/in.txt"), "needle").unwrap();
        fs::write(t.path().join("home/in.txt"), "needle").unwrap();
        let dev: crate::pwalk::DeviceFn =
            Arc::new(|p: &Path| Some(if p.ends_with("mnt") { 2 } else { 1 }));
        let (mut hits, s) = search_arrival(t.path(), &q("*", None), &env(dev, 4));
        sort_hits(&mut hits);
        assert_eq!(
            rels(&hits),
            ["home", "home/in.txt", "mnt"],
            "mnt shows but is not searched"
        );
        assert_eq!(s.skipped, 0);
    }

    #[test]
    fn snippets_turn_tabs_to_spaces_and_center_on_the_match() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("a.txt"), "\tindented\tneedle\n").unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(hits[0].line.as_ref().unwrap().1, "indented needle");
        let line = format!("{}needle{}", "x".repeat(1000), "y".repeat(1000));
        fs::write(t.path().join("a.txt"), line).unwrap();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        let snip = &hits[0].line.as_ref().unwrap().1;
        assert!(snip.contains("needle"), "{snip}");
        assert!(snip.starts_with('…'), "cut at the front: {snip}");
        assert!(snip.chars().count() <= SNIPPET + 1);
    }

    #[test]
    fn a_missing_root_is_one_skipped_folder() {
        let t = tempfile::tempdir().unwrap();
        let (hits, s) = search(&t.path().join("gone"), &q("*", None));
        assert!(hits.is_empty());
        assert_eq!(s.skipped, 1);
    }

    // ---- HDIR-167: the parallel walk ----

    use std::sync::atomic::AtomicUsize;

    fn hit_at(rel: &str) -> Hit {
        Hit {
            rel: PathBuf::from(rel),
            is_dir: false,
            line: None,
            ..Default::default()
        }
    }

    #[test]
    fn hits_are_put_in_path_order_a_folder_before_its_contents() {
        // component by component, not as one string: `a-b/x` is after `a/x`
        // (a < a-b) though `-` sorts before `/`, and `a.txt` is after `a/x`
        let mut hits: Vec<Hit> = ["a.txt", "a-b/x", "a/x", "Z", "a/b/c", "a", "a-b", "한글/가"]
            .into_iter()
            .map(hit_at)
            .collect();
        sort_hits(&mut hits);
        assert_eq!(
            rels(&hits),
            ["Z", "a", "a/b/c", "a/x", "a-b", "a-b/x", "a.txt", "한글/가"]
        );
    }

    #[test]
    fn the_sorted_hits_are_in_the_order_the_old_walk_gave() {
        // what the depth-first walk with names sorted in each folder gave
        let t = tempfile::tempdir().unwrap();
        for d in ["a", "a-b", "a/b", "a/b/c", "한글", "Z"] {
            fs::create_dir_all(t.path().join(d)).unwrap();
        }
        for f in ["a.txt", "a/x", "a-b/x", "a/b/c/y", "한글/가", "Z/z", "m"] {
            fs::write(t.path().join(f), "").unwrap();
        }
        let (hits, _) = search(t.path(), &q("", None));
        assert_eq!(
            rels(&hits),
            [
                "Z",
                "Z/z",
                "a",
                "a/b",
                "a/b/c",
                "a/b/c/y",
                "a/x",
                "a-b",
                "a-b/x",
                "a.txt",
                "m",
                "한글",
                "한글/가"
            ]
        );
    }

    #[cfg(unix)]
    fn special_entries(root: &Path) {
        use std::os::unix::fs::symlink;
        fs::write(root.join("file.dat"), "needle").unwrap();
        fs::create_dir(root.join("dir.dat")).unwrap();
        symlink(root.join("file.dat"), root.join("link-file.dat")).unwrap();
        symlink(root.join("dir.dat"), root.join("link-dir.dat")).unwrap();
        symlink(root.join("gone"), root.join("dangling.dat")).unwrap();
        let fifo = std::ffi::CString::new(root.join("pipe.dat").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        symlink(root.join("pipe.dat"), root.join("link-pipe.dat")).unwrap();
        std::mem::forget(std::os::unix::net::UnixListener::bind(root.join("sock.dat")).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn entries_of_every_type_match_by_name() {
        let t = tempfile::tempdir().unwrap();
        special_entries(t.path());
        let (hits, s) = search(t.path(), &q("*.dat", None));
        assert_eq!(
            rels(&hits),
            [
                "dangling.dat",
                "dir.dat",
                "file.dat",
                "link-dir.dat",
                "link-file.dat",
                "link-pipe.dat",
                "pipe.dat",
                "sock.dat"
            ]
        );
        let dirs: Vec<_> = hits
            .iter()
            .filter(|h| h.is_dir)
            .map(|h| h.rel.clone())
            .collect();
        assert_eq!(
            dirs,
            [PathBuf::from("dir.dat"), PathBuf::from("link-dir.dat")],
            "a link to a folder is a folder hit, the rest are not"
        );
        assert_eq!(s.skipped, 0);
        // a pattern for folders only still finds the link to a folder
        let (hits, _) = search(t.path(), &q("*.dat/", None));
        assert_eq!(rels(&hits), ["dir.dat", "link-dir.dat"]);
    }

    #[cfg(unix)]
    #[test]
    fn content_search_opens_regular_files_and_links_to_them_only() {
        let t = tempfile::tempdir().unwrap();
        special_entries(t.path());
        let root = t.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(search(&root, &q("*.dat", Some("needle"))));
        });
        let (hits, s) = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("the search must not block on a FIFO");
        assert_eq!(rels(&hits), ["file.dat", "link-file.dat"]);
        assert_eq!(s.skipped, 0, "a dangling link or a FIFO is no error");
    }

    #[test]
    fn the_cap_is_exact_with_several_threads() {
        let t = tempfile::tempdir().unwrap();
        for d in 0..4 {
            fs::create_dir(t.path().join(format!("d{d}"))).unwrap();
            for i in 0..1400 {
                fs::write(t.path().join(format!("d{d}/f{i:04}")), "").unwrap();
            }
        }
        let (hits, s) = search_arrival(t.path(), &q("f*", None), &Env::system());
        assert_eq!(hits.len(), MAX_RESULTS, "never one more");
        assert_eq!(s.found, MAX_RESULTS);
        assert!(s.capped && !s.cancelled);
        let mut seen: Vec<_> = hits.iter().map(|h| h.rel.clone()).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), MAX_RESULTS, "no hit twice");
    }

    #[test]
    fn exactly_the_cap_of_hits_is_not_capped() {
        let t = tempfile::tempdir().unwrap();
        for d in 0..4 {
            fs::create_dir(t.path().join(format!("d{d}"))).unwrap();
        }
        for i in 0..MAX_RESULTS {
            fs::write(t.path().join(format!("d{}/f{i:04}", i % 4)), "").unwrap();
        }
        // the folders themselves do not match
        let (hits, s) = search_arrival(t.path(), &q("f*", None), &Env::system());
        assert_eq!((hits.len(), s.found), (MAX_RESULTS, MAX_RESULTS));
        assert!(!s.capped, "there was no one more hit");
        // one more: capped
        fs::write(t.path().join("d0/f_extra"), "").unwrap();
        let (hits, s) = search_arrival(t.path(), &q("f*", None), &Env::system());
        assert_eq!(hits.len(), MAX_RESULTS);
        assert!(s.capped);
    }

    #[test]
    fn skipped_files_are_counted_exactly_across_threads() {
        let t = tempfile::tempdir().unwrap();
        for d in 0..4 {
            fs::create_dir(t.path().join(format!("d{d}"))).unwrap();
            // sparse where the filesystem has them: no 64 MiB is written
            let f = fs::File::create(t.path().join(format!("d{d}/big"))).unwrap();
            f.set_len(MAX_FILE_BYTES + 1).unwrap();
            fs::write(t.path().join(format!("d{d}/small")), "needle").unwrap();
        }
        let (hits, s) = search(t.path(), &q("*", Some("needle")));
        assert_eq!(hits.len(), 4, "only the small ones");
        assert_eq!(s.skipped, 4, "every big one, once");
    }

    #[test]
    fn cancel_is_seen_in_a_wide_folder() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..3000 {
            let p = t.path().join(format!("f{i:04}"));
            fs::write(&p, "").unwrap_or_else(|e| panic!("{}: {e:?}", p.display()));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let n = Arc::new(AtomicUsize::new(0));
        let (c, k) = (Arc::clone(&cancel), Arc::clone(&n));
        let sink: Sink = Arc::new(move |_| {
            if k.fetch_add(1, Ordering::SeqCst) == 2 {
                c.store(true, Ordering::Relaxed);
            }
            true
        });
        let s = run(t.path(), &q("*", None), &cancel, sink);
        assert!(s.cancelled && !s.capped);
        let n = n.load(Ordering::SeqCst);
        assert!(
            (3..100).contains(&n),
            "stopped at once, not at the end: {n}"
        );
    }

    #[test]
    fn a_closed_sink_ends_the_walk() {
        let t = tempfile::tempdir().unwrap();
        for i in 0..3000 {
            fs::write(t.path().join(format!("f{i:04}")), "").unwrap();
        }
        let n = Arc::new(AtomicUsize::new(0));
        let k = Arc::clone(&n);
        let sink: Sink = Arc::new(move |_| {
            k.fetch_add(1, Ordering::SeqCst);
            false
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let s = run(t.path(), &q("*", None), &cancel, sink);
        assert!(s.cancelled, "nobody listens: the walk is cut short");
        assert!(n.load(Ordering::SeqCst) < 100);
    }

    #[test]
    fn a_scan_polls_the_stop_between_chunks() {
        let t = tempfile::tempdir().unwrap();
        let line = format!("{}\n", "x".repeat(10_000));
        fs::write(t.path().join("big.txt"), line.repeat(500)).unwrap();
        let polls = AtomicUsize::new(0);
        let stop = || polls.fetch_add(1, Ordering::SeqCst) >= 3;
        let r = scan(
            &t.path().join("big.txt"),
            &folded("needle"),
            &Asks::BIDDEN,
            &stop,
            true,
        );
        assert!(matches!(r, Scan::Stopped));
        assert!(polls.load(Ordering::SeqCst) <= 5, "stopped inside the file");
        let r = scan(
            &t.path().join("big.txt"),
            &folded("needle"),
            &Asks::BIDDEN,
            &|| false,
            true,
        );
        assert!(matches!(r, Scan::Miss));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_as_the_root_is_searched_like_its_folder() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("real")).unwrap();
        fs::write(t.path().join("real/f.txt"), "needle").unwrap();
        std::os::unix::fs::symlink(t.path().join("real"), t.path().join("start")).unwrap();
        let (hits, s) = search(&t.path().join("start"), &q("*", Some("needle")));
        assert_eq!(rels(&hits), ["f.txt"]);
        assert_eq!(s.skipped, 0);
    }

    #[test]
    fn an_alias_folder_is_not_entered_from_above() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("twin")).unwrap();
        fs::create_dir(t.path().join("other")).unwrap();
        fs::write(t.path().join("twin/f.txt"), "").unwrap();
        fs::write(t.path().join("other/f.txt"), "").unwrap();
        let mut e = Env::system();
        e.alias = Arc::new(|p: &Path| p.ends_with("twin"));
        let (mut hits, _) = search_arrival(t.path(), &q("*", None), &e);
        sort_hits(&mut hits);
        assert_eq!(rels(&hits), ["other", "other/f.txt"]);
        // searching from inside it is allowed
        let (mut hits, _) = search_arrival(&t.path().join("twin"), &q("*", None), &e);
        sort_hits(&mut hits);
        assert_eq!(rels(&hits), ["f.txt"]);
    }

    #[test]
    fn a_panic_in_a_walker_comes_out_of_run() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join("d")).unwrap();
        let dev: crate::pwalk::DeviceFn = {
            let root = t.path().to_path_buf();
            Arc::new(move |p: &Path| {
                assert!(p == root, "the device lookup of a folder broke");
                Some(1)
            })
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let sink: Sink = Arc::new(|_| true);
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_with(t.path(), &q("*", None), &cancel, sink, &env(dev, 2))
        }));
        assert!(got.is_err(), "not reported as a finished search");
    }

    #[test]
    fn name_only_search_queues_no_file_and_content_search_only_matching_ones() {
        use crate::pwalk::{Flow, Leaf, LeafKind, Visit};
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&sent);
        let sink: Sink = Arc::new(move |h| {
            log.lock().unwrap().push(h);
            true
        });
        let make = |query: &Query| {
            Finder::new(
                Path::new("/r"),
                query,
                query
                    .text
                    .as_deref()
                    .map(|t| Needle::compile(t, false, false).unwrap()),
                Arc::new(AtomicBool::new(false)),
                Arc::clone(&sink),
                &env(Arc::new(|_| None), 1),
            )
        };
        let leaf = |name: &'static str, path: &'static str, kind| Leaf {
            path: Path::new(path),
            name,
            link: false,
            kind,
        };
        // names only: a match is the hit, a file is never queued
        let f = make(&q("*.rs", None));
        let flow = f.leaf(&leaf("a.rs", "/r/x/a.rs", LeafKind::File));
        assert!(matches!(flow, Flow::Skip), "taken, not queued");
        assert!(matches!(
            f.leaf(&leaf("a.txt", "/r/x/a.txt", LeafKind::File)),
            Flow::Skip
        ));
        assert_eq!(rels(&sent.lock().unwrap()), ["x/a.rs"]);
        // with text: only a matching name that can be read is queued
        let f = make(&q("*.rs", Some("t")));
        let file = |n, p| f.leaf(&leaf(n, p, LeafKind::File));
        assert!(matches!(file("a.rs", "/r/a.rs"), Flow::Continue));
        assert!(matches!(file("a.txt", "/r/a.txt"), Flow::Skip));
        let other = f.leaf(&leaf("p.rs", "/r/p.rs", LeafKind::Other));
        assert!(matches!(other, Flow::Skip), "a FIFO is never opened");
        let gone = f.leaf(&leaf("d.rs", "/r/d.rs", LeafKind::Dangling));
        assert!(matches!(gone, Flow::Skip));
        assert_eq!(sent.lock().unwrap().len(), 1, "no hit before a scan");
    }

    #[test]
    fn a_root_that_is_a_file_is_nothing_to_search() {
        let t = tempfile::tempdir().unwrap();
        fs::write(t.path().join("f.txt"), "needle").unwrap();
        for query in [q("*", Some("needle")), q("*", None)] {
            let (hits, s) = search(&t.path().join("f.txt"), &query);
            assert!(hits.is_empty(), "{hits:?}");
            assert_eq!(s.skipped, 1, "as the folder that could not be read");
        }
    }

    #[test]
    fn ignore_files_never_hide_anything() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::create_dir_all(r.join(".git")).unwrap(); // a repository: its rules would apply
        fs::write(r.join(".gitignore"), "ignored/\n*.log\n").unwrap();
        fs::write(r.join(".ignore"), "*.tmp\n").unwrap();
        fs::create_dir(r.join("ignored")).unwrap();
        fs::write(r.join("ignored/in.txt"), "needle").unwrap();
        for f in ["x.log", "y.tmp", "keep.txt"] {
            fs::write(r.join(f), "needle").unwrap();
        }
        let (hits, _) = search(r, &q("*", Some("needle")));
        assert_eq!(
            rels(&hits),
            ["ignored/in.txt", "keep.txt", "x.log", "y.tmp"]
        );
        let (hits, _) = search(r, &q("*", None));
        assert_eq!(
            rels(&hits),
            ["ignored", "ignored/in.txt", "keep.txt", "x.log", "y.tmp"]
        );
    }

    #[test]
    fn alias202_search_reads_each_nested_look_alike_by_its_own_name() {
        let d = crate::testutil::AliasDir::new();
        d.nested("sub");
        // a plain root, as the panel gives it
        let root = d.root().join("sub");
        let rels = |hits: &[Hit]| {
            let mut v: Vec<String> = hits
                .iter()
                .map(|h| h.rel.to_string_lossy().replace('\\', "/"))
                .collect();
            v.sort();
            v
        };
        let (names, _) = search(&root, &q("*", None));
        assert_eq!(
            rels(&names),
            ["a.txt", "a.txt.", "foo", "foo.", "foo./x", "foo/x"]
        );
        // content: only the items that really hold the text, with their own line
        let (hits, s) = search(&root, &q("*", Some("dot")));
        assert_eq!(rels(&hits), ["a.txt.", "foo./x"], "{s:?}");
        let line = |rel: &str| {
            hits.iter()
                .find(|h| h.rel == Path::new(rel))
                .and_then(|h| h.line.clone())
                .map(|(_, t)| t)
        };
        assert_eq!(line("a.txt.").as_deref(), Some("A-dot"));
        assert_eq!(line("foo./x").as_deref(), Some("X-foo-dot!"));
        let (hits, _) = search(&root, &q("*", Some("X-foo")));
        assert_eq!(rels(&hits), ["foo./x", "foo/x"]);
    }

    // ---- HDIR-213: size and time of a hit ----

    fn hit_named<'a>(hits: &'a [Hit], rel: &str) -> &'a Hit {
        hits.iter()
            .find(|h| h.rel == Path::new(rel))
            .unwrap_or_else(|| panic!("no hit {rel}: {:?}", rels(hits)))
    }

    #[test]
    fn hits_carry_the_size_and_time_of_files_and_the_time_of_folders() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*", None));
        let a = hit_named(&hits, "a.rs");
        assert_eq!(a.size, Some("fn main() {}\n".len() as u64));
        let want = fs::metadata(t.path().join("a.rs"))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(a.modified, Some(want));
        let dir = hit_named(&hits, "src");
        assert!(dir.is_dir);
        assert_eq!(dir.size, None, "a folder shows [ SubDir ], no size");
        assert!(dir.modified.is_some());
        let korean = hit_named(&hits, "한글 폴더/내 파일.txt");
        assert!(korean.size.is_some() && korean.modified.is_some());
    }

    #[test]
    fn content_hits_carry_size_and_time_too() {
        let t = tree();
        let (hits, _) = search(t.path(), &q("*", Some("needle")));
        let h = hit_named(&hits, "src/b.rs");
        assert_eq!(h.size, Some("// one\n// Needle here\n".len() as u64));
        assert!(h.modified.is_some());
    }

    #[test]
    fn a_hit_that_cannot_be_read_has_no_size_and_is_not_skipped() {
        let t = tempfile::tempdir().unwrap();
        let gone = t.path().join("gone.txt");
        assert_eq!(stat_of(&gone, false), (None, None));
        // the finder lists it all the same, and does not count it as skipped
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = Arc::clone(&got);
        let sink: Sink = Arc::new(move |h| {
            g.lock().unwrap().push(h);
            true
        });
        let finder = Finder::new(
            t.path(),
            &q("*", None),
            None,
            Arc::new(AtomicBool::new(false)),
            sink,
            &env(Arc::new(|_| None), 1),
        );
        finder.emit(&gone, false);
        let got = got.lock().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].size, got[0].modified), (None, None));
        assert_eq!(finder.skipped.load(Ordering::SeqCst), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_measured_itself_and_a_broken_link_still_has_a_time() {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        fs::write(r.join("big.dat"), vec![0u8; 5000]).unwrap();
        std::os::unix::fs::symlink(r.join("big.dat"), r.join("l.dat")).unwrap();
        std::os::unix::fs::symlink(r.join("nowhere"), r.join("broken.dat")).unwrap();
        let (hits, _) = search(r, &q("*.dat", None));
        let link = hit_named(&hits, "l.dat");
        let own = fs::symlink_metadata(r.join("l.dat")).unwrap().len();
        assert_eq!(link.size, Some(own));
        assert_ne!(link.size, Some(5000), "the target is not followed");
        let broken = hit_named(&hits, "broken.dat");
        assert!(broken.size.is_some() && broken.modified.is_some());
    }

    #[test]
    fn a_hit_that_is_not_downloaded_is_told_by_its_listing() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(5);
        let listed = |_: &Path| {
            Some(crate::cloud::ListedEntry {
                size: 42,
                modified: Some(at),
                ..Default::default()
            })
        };
        // nothing is there: a look at the path itself would tell nothing
        let gone = Path::new("/nowhere/한 글 it's");
        assert_eq!(stat_with(gone, false, &listed), (Some(42), Some(at)));
        assert_eq!(stat_with(gone, true, &listed), (None, Some(at)));
        assert_eq!(stat_with(gone, false, &|_| None), (None, None));
    }
}
