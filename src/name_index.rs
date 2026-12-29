//! HDIR-501: a file by its name anywhere on this computer, asked of the
//! index the system keeps (Spotlight on macOS, `plocate` or `locate` on
//! Linux) instead of walking the disk.
//!
//! The index is asked for more than is wanted (case aside, `?` as `*`), and
//! every answer goes through the pattern the user typed ([`Matcher`]), as in
//! a search below a folder. An index knows the past: what is gone since is
//! left out, and hidden files are when the panel does not show them.

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, SystemTime};

use crate::i18n::t;
use crate::pattern::Matcher;
use crate::search::{Hit, Summary};
use crate::search_view::{Msg, deliver};
use crate::session::Cmd;

const MDFIND: &str = "/usr/bin/mdfind";
const MDUTIL: &str = "/usr/bin/mdutil";

/// Stderr kept, in bytes.
const ERR_MAX: u64 = 16 * 1024;

/// What answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tool {
    /// `mdfind` of macOS.
    Spotlight,
    /// `plocate`, `mlocate` or the `locate` of GNU findutils, by its path.
    Locate(PathBuf),
}

impl Tool {
    /// For the title of the results.
    pub fn name(&self) -> &'static str {
        match self {
            Tool::Spotlight => "Spotlight",
            Tool::Locate(p) if p.file_name().is_some_and(|n| n == "plocate") => "plocate",
            Tool::Locate(_) => "locate",
        }
    }
}

pub type FindTool = Arc<dyn Fn() -> Result<Tool, String> + Send + Sync>;

/// What a search of the index needs of the world (tests replace it).
#[derive(Clone)]
pub struct Env {
    pub tool: FindTool,
    pub cmd: Arc<dyn Cmd>,
    /// The databases of `locate`: the newest one tells how old they are.
    pub databases: Vec<PathBuf>,
}

impl Env {
    pub fn system() -> Env {
        Env {
            tool: Arc::new(find_tool),
            cmd: Arc::new(crate::session::SystemCmd),
            databases: [
                "/var/lib/plocate/plocate.db",
                "/var/lib/mlocate/mlocate.db",
                "/var/cache/locate/locatedb",
                "/var/lib/locate/locatedb",
            ]
            .map(PathBuf::from)
            .to_vec(),
        }
    }
}

/// The index of this computer, or why there is none.
fn find_tool() -> Result<Tool, String> {
    // (no test asks the index of a person's computer)
    if cfg!(test) {
        return Err("no index in tests".into());
    }
    if cfg!(windows) {
        return Err(t(
            "Windows에서는 아직 지원하지 않음",
            "Not supported on Windows yet",
        )
        .into());
    }
    if cfg!(target_os = "macos") {
        return Ok(Tool::Spotlight);
    }
    use crate::packages_run::Runner;
    let programs = crate::packages_run::LocalRunner::system();
    let found = ["plocate", "locate"].iter();
    let found = found.filter_map(|p| programs.find_program(p)).next();
    found.map(Tool::Locate).ok_or_else(|| {
        t(
            "색인 프로그램이 없음 (plocate를 설치하고 sudo updatedb)",
            "There is no index (install plocate, then sudo updatedb)",
        )
        .into()
    })
}

/// One search.
pub struct Job {
    pub env: Env,
    pub name: Matcher,
    pub hidden: bool,
    /// Hits kept at most.
    pub most: usize,
}

/// The commands that ask `tool` for the names of `name`.
pub fn commands(tool: &Tool, name: &Matcher) -> Vec<Vec<OsString>> {
    let globs = name.globs();
    match tool {
        Tool::Spotlight => {
            let one = |g: &String| format!("kMDItemFSName == '{}'c", in_quotes(g));
            let query = globs.iter().map(one).collect::<Vec<_>>().join(" || ");
            vec![[MDFIND, "-0", &query].map(OsString::from).to_vec()]
        }
        Tool::Locate(program) => {
            let mut all: Vec<String> = Vec::new();
            for g in globs.iter().map(|g| for_locate(g)) {
                use unicode_normalization::UnicodeNormalization;
                // a disk may hold a name composed or in pieces
                let pieces: String = g.nfd().collect();
                all.extend((pieces != g).then_some(pieces).into_iter().chain([g]).rev());
            }
            all.into_iter()
                .map(|g| {
                    // (without a language `plocate` refuses a Hangul name)
                    let mut argv = ["/usr/bin/env", "LC_ALL=C.UTF-8"]
                        .map(OsString::from)
                        .to_vec();
                    argv.push(program.clone().into_os_string());
                    argv.extend(["-b", "-i", "-0", "--"].map(OsString::from));
                    argv.push(g.into());
                    argv
                })
                .collect()
        }
    }
}

/// `glob` between the quotes of a Spotlight query.
fn in_quotes(glob: &str) -> String {
    let mut out = String::with_capacity(glob.len());
    for c in glob.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push('*'),
            c if c.is_control() => out.push('*'),
            c => out.push(c),
        }
    }
    out
}

/// `glob` without the wildcards that only `locate` knows.
fn for_locate(glob: &str) -> String {
    let mut out = String::with_capacity(glob.len());
    for c in glob.chars() {
        let c = if matches!(c, '[' | ']' | '\\') {
            '*'
        } else {
            c
        };
        if c != '*' || !out.ends_with('*') {
            out.push(c);
        }
    }
    out
}

/// Whether every pattern names something: an index is not asked for all
/// files.
pub fn names_something(name: &Matcher) -> bool {
    let globs = name.globs();
    !globs.is_empty()
        && globs
            .iter()
            .all(|g| for_locate(g).chars().any(|c| c != '*'))
}

/// Whether a part of `path` below the root is a hidden name.
fn is_hidden(path: &Path) -> bool {
    let dotted = |c: Component| matches!(c, Component::Normal(n) if crate::platform::os_bytes(n).starts_with(b"."));
    path.components().any(dotted)
}

/// `path` as a hit, or `None` when nothing is there any more.
fn look(path: &Path) -> Option<Hit> {
    let hit = |is_dir, size: Option<u64>, modified| Hit {
        rel: path.to_path_buf(),
        is_dir,
        size: size.filter(|_| !is_dir),
        modified,
        ..Hit::default()
    };
    // a marked entry: the look below could download it
    if let Some(e) = crate::cloud::listed_away(path) {
        return Some(hit(e.dir, Some(e.size), e.modified));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) => Some(hit(m.is_dir(), Some(m.len()), m.modified().ok())),
        Err(e) if gone(&e) => None,
        // it is there, and says no more
        Err(_) => Some(hit(false, None, None)),
    }
}

fn gone(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    matches!(e.kind(), NotFound | NotADirectory)
}

/// Ask the index and send what is found to `tx`, then how it ended. Blocking:
/// for a worker that nobody joins. `kill` stops the command that runs, and
/// `slot` is let go of before the page hears of the end.
pub(crate) fn run<S>(
    job: &Job,
    tx: &SyncSender<Msg>,
    cancel: &AtomicBool,
    kill: &crate::follow_src::Kill,
    waited: &AtomicUsize,
    slot: S,
) {
    let end = match search(job, tx, cancel, kill, waited) {
        Ok(sum) => Msg::Done(sum),
        Err(why) => Msg::Failed(why),
    };
    drop(slot);
    let _ = deliver(tx, end, cancel, waited);
}

fn search(
    job: &Job,
    tx: &SyncSender<Msg>,
    cancel: &AtomicBool,
    kill: &crate::follow_src::Kill,
    waited: &AtomicUsize,
) -> Result<Summary, String> {
    let tool = (job.env.tool)()?;
    let send = |m| deliver(tx, m, cancel, waited);
    send(Msg::Tool(tool.name()));
    let mut sum = Summary::default();
    let mut seen = HashSet::new();
    let mut answers = 0usize;
    let mut complaint = None;
    let stopped = || kill.is_closed() || cancel.load(Ordering::Relaxed);
    'ask: for argv in commands(&tool, &job.name) {
        if stopped() {
            break;
        }
        let crate::session::Stream {
            stdout,
            stderr,
            handle,
        } = job.env.cmd.spawn_stream(&argv)?;
        // closed while it started: it must not run on
        if !kill.register(Arc::clone(&handle)) {
            handle.kill();
            handle.wait();
            break;
        }
        let errs = std::thread::Builder::new()
            .name("hdir-index-err".into())
            .spawn(move || first_line(stderr));
        let mut stdout = BufReader::new(stdout);
        let mut record = Vec::new();
        let mut done = false;
        while !done {
            record.clear();
            match stdout.read_until(0, &mut record) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            if record.last() == Some(&0) {
                record.pop();
            }
            let path = PathBuf::from(crate::platform::os_from_bytes(std::mem::take(&mut record)));
            answers += 1;
            let Some(hit) = wanted(job, path, &mut seen, &mut sum) else {
                continue;
            };
            if sum.found == job.most {
                sum.capped = true;
                done = true;
            } else if send(Msg::Hit(hit)) {
                sum.found += 1;
            } else {
                done = true;
            }
        }
        let end = done || stopped();
        if end {
            handle.kill();
        }
        let code = handle.wait();
        let err = errs.ok().and_then(|h| h.join().ok()).flatten();
        if end {
            break 'ask;
        }
        // (`locate` ends with 1 when it knows no such name, and says nothing)
        if code != Some(0) {
            complaint = complaint.or(err);
        }
    }
    sum.cancelled = stopped();
    if let (false, 0, Some(why)) = (sum.cancelled, answers, complaint) {
        return Err(why);
    }
    match tool {
        Tool::Spotlight if answers == 0 && !stopped() => spotlight_is_on(&*job.env.cmd)?,
        Tool::Spotlight => {}
        Tool::Locate(_) => sum.index_days = age_in_days(&job.env.databases, SystemTime::now()),
    }
    Ok(sum)
}

/// The answer `path` as a hit when it is one for the user.
/// (Several patterns may find the same one: `seen`.)
fn wanted(job: &Job, path: PathBuf, seen: &mut HashSet<PathBuf>, sum: &mut Summary) -> Option<Hit> {
    let name = path.file_name().filter(|_| path.is_absolute())?;
    let name = name.to_string_lossy().into_owned();
    // (a pattern for folders may match a file here: told apart below)
    if !job.name.filters(&name, true) || !seen.insert(path.clone()) {
        return None;
    }
    let hit = look(&path).filter(|h| job.name.filters(&name, h.is_dir))?;
    if !job.hidden && is_hidden(&path) {
        sum.hidden += 1;
        return None;
    }
    Some(hit)
}

/// The first line of what a command complained about.
fn first_line(from: impl Read) -> Option<String> {
    let mut all = Vec::new();
    let mut from = from;
    let _ = from.by_ref().take(ERR_MAX).read_to_end(&mut all);
    // (the rest is read, or the command would wait for a reader)
    let _ = std::io::copy(&mut from, &mut std::io::sink());
    let text = String::from_utf8_lossy(&all);
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(crate::search_view::clean(line))
}

/// Spotlight knew no such name: an error when it knows none at all.
fn spotlight_is_on(cmd: &dyn Cmd) -> Result<(), String> {
    let out = cmd.run(&[MDUTIL, "-s", "/"].map(OsString::from));
    let text = String::from_utf8_lossy(&out.stdout);
    match text.contains("Indexing disabled") || text.contains("No index") {
        true => Err(t(
            "Spotlight 색인이 꺼져 있음 (시스템 설정에서 켬)",
            "Spotlight does not index this disk (see System Settings)",
        )
        .into()),
        false => Ok(()),
    }
}

/// How many days ago the newest of `databases` was written; 0 when that is
/// not known.
fn age_in_days(databases: &[PathBuf], now: SystemTime) -> u64 {
    let written = |p: &PathBuf| std::fs::metadata(p).ok()?.modified().ok();
    let newest = databases.iter().filter_map(written).max();
    let age = newest.and_then(|at| now.duration_since(at).ok());
    age.unwrap_or(Duration::ZERO).as_secs() / 86_400
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(tool: &Tool, text: &str) -> Vec<Vec<String>> {
        let all = commands(tool, &Matcher::new(text));
        let one = |c: Vec<OsString>| c.iter().map(|a| a.to_str().unwrap().to_string()).collect();
        all.into_iter().map(one).collect()
    }

    fn query(text: &str) -> String {
        let all = asked(&Tool::Spotlight, text);
        assert_eq!(all.len(), 1, "one question for all the patterns");
        assert_eq!(all[0][..2], [MDFIND, "-0"]);
        assert_eq!(all[0].len(), 3);
        all[0][2].clone()
    }

    #[test]
    fn spotlight_is_asked_for_the_name_with_case_aside() {
        assert_eq!(query("Report"), "kMDItemFSName == '*report*'c");
        assert_eq!(query("*.toml"), "kMDItemFSName == '*.toml'c");
        // `?` is no wildcard there, and a folder is told apart afterwards
        assert_eq!(query("a?c*/"), "kMDItemFSName == 'a*c*'c");
        assert_eq!(query("보고서"), "kMDItemFSName == '*보고서*'c");
        assert_eq!(
            query("a.txt; *.md"),
            "kMDItemFSName == '*a.txt*'c || kMDItemFSName == '*.md'c"
        );
    }

    /// What is typed stays a name: it ends no string and adds no condition.
    #[test]
    fn a_name_cannot_leave_the_question() {
        assert_eq!(query("it's"), r"kMDItemFSName == '*it\'s*'c");
        assert_eq!(query(r"a\' || x"), r"kMDItemFSName == '*a*\' || x*'c");
        assert_eq!(query("a\nb\"c"), "kMDItemFSName == '*a*b\"c*'c");
    }

    #[test]
    fn locate_is_asked_once_for_each_pattern() {
        let tool = Tool::Locate("/usr/bin/plocate".into());
        let line = |g: &str| {
            let words = "/usr/bin/env LC_ALL=C.UTF-8 /usr/bin/plocate -b -i -0 --";
            let mut words: Vec<String> = words.split(' ').map(String::from).collect();
            words.push(g.into());
            words
        };
        assert_eq!(asked(&tool, "Report"), [line("*report*")]);
        assert_eq!(asked(&tool, "-rf;*.md"), [line("*-rf*"), line("*.md")]);
        // brackets and backslashes are wildcards there, and names here
        assert_eq!(asked(&tool, r"a[1]\b?"), [line("a*1*b*")]);
        assert_eq!(asked(&tool, "İst"), [line("*i*st*")]);
        // a disk may hold a name composed or in pieces
        let both = asked(&tool, "é");
        assert_eq!(both, [line("*é*"), line("*e\u{301}*")]);
    }

    #[test]
    fn the_index_is_not_asked_for_everything() {
        for all in ["", "*", " ; ", "?", "a.txt;*", "**/", "/", "[]"] {
            assert!(!names_something(&Matcher::new(all)), "{all:?}");
        }
        for some in ["a", "*.md", "가", "a?", "x/", "a;b"] {
            assert!(names_something(&Matcher::new(some)), "{some:?}");
        }
    }

    use crate::follow_src::Kill;
    use crate::search::MAX_RESULTS;
    use crate::session::CmdOutput;
    use crate::testutil::{FakeCmd, fail, ok};
    use std::sync::mpsc;

    /// What the page hears of a search with these answers of the index.
    fn heard(
        tool: Tool,
        text: &str,
        hidden: bool,
        answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static,
    ) -> (Vec<Hit>, Result<Summary, String>, Arc<FakeCmd>) {
        let cmd = FakeCmd::new(answer);
        let job = Job {
            env: Env {
                tool: Arc::new(move || Ok(tool.clone())),
                cmd: Arc::<FakeCmd>::clone(&cmd),
                databases: Vec::new(),
            },
            name: Matcher::new(text),
            hidden,
            most: MAX_RESULTS,
        };
        let (tx, rx) = mpsc::sync_channel(MAX_RESULTS + 8);
        let (cancel, kill) = (AtomicBool::new(false), Kill::default());
        run(&job, &tx, &cancel, &kill, &AtomicUsize::new(0), ());
        drop(tx);
        let mut hits = Vec::new();
        let mut end = None;
        for msg in rx {
            match msg {
                Msg::Hit(h) => hits.push(h),
                Msg::Done(s) => end = Some(Ok(s)),
                Msg::Failed(e) => end = Some(Err(e)),
                Msg::Tool(_) => {}
            }
        }
        (hits, end.expect("no end"), cmd)
    }

    fn locate() -> Tool {
        Tool::Locate("/usr/bin/plocate".into())
    }

    fn records(paths: &[PathBuf]) -> String {
        let one = |p: &PathBuf| format!("{}\0", p.display());
        paths.iter().map(one).collect()
    }

    #[test]
    fn what_the_index_says_is_looked_at_before_it_is_shown() {
        // (the usual name of a temp folder is a hidden one)
        let dir = tempfile::Builder::new().prefix("w").tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(at.join("보고서 폴더")).unwrap();
        std::fs::create_dir_all(at.join(".cache")).unwrap();
        for f in ["a 보고서's.txt", ".cache/보고서.txt", "other.txt"] {
            std::fs::write(at.join(f), "abc").unwrap();
        }
        // twice, gone since, hidden, no match, not a path
        let all = records(&[
            at.join("보고서 폴더"),
            at.join("a 보고서's.txt"),
            at.join("a 보고서's.txt"),
            at.join("없는 보고서.txt"),
            at.join(".cache/없는 보고서.txt"),
            at.join("other.txt/보고서"),
            at.join(".cache/보고서.txt"),
            at.join("other.txt"),
            "보고서.txt".into(),
            PathBuf::new(),
        ]);
        let said = all.clone();
        let (hits, end, _) = heard(locate(), "보고서", false, move |_| ok(&said));
        let shown: Vec<_> = hits.iter().map(|h| (h.rel.clone(), h.is_dir)).collect();
        let want = [
            (at.join("보고서 폴더"), true),
            (at.join("a 보고서's.txt"), false),
        ];
        assert_eq!(shown, want);
        assert_eq!((hits[0].size, hits[1].size), (None, Some(3)));
        let sum = end.unwrap();
        assert_eq!((sum.found, sum.hidden), (2, 1), "{sum:?}");
        let said = all.clone();
        let (hits, end, _) = heard(locate(), "보고서", true, move |_| ok(&said));
        assert_eq!((hits.len(), end.unwrap().hidden), (3, 0));
        // a pattern for folders
        let (hits, _, _) = heard(locate(), "보고서*/", true, move |_| ok(&all));
        assert_eq!(hits.len(), 1);
        assert!(hits[0].is_dir);
    }

    #[test]
    fn every_pattern_is_asked_and_a_file_is_shown_once() {
        let dir = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(at.join("ab.md"), "").unwrap();
        let all = records(&[at.join("ab.md")]);
        let (hits, end, cmd) = heard(locate(), "ab;*.md", true, move |_| ok(&all));
        assert_eq!((hits.len(), end.unwrap().found), (1, 1));
        assert_eq!(cmd.log.lock().unwrap().len(), 2);
    }

    #[test]
    fn an_index_that_cannot_answer_says_why() {
        // nothing of that name: 1, without a word
        let (hits, end, _) = heard(locate(), "nope", false, |_| fail(1, ""));
        assert_eq!((hits.len(), end), (0, Ok(Summary::default())));
        let no_db = "\nplocate: /var/lib/plocate/plocate.db: No such file\u{1b}[31m\nmore\n";
        let (_, end, _) = heard(locate(), "nope", false, move |_| fail(1, no_db));
        let told = "plocate: /var/lib/plocate/plocate.db: No such file?[31m";
        assert_eq!(end, Err(told.into()));
    }

    #[test]
    fn spotlight_that_is_off_is_told_apart_from_no_such_name() {
        let state = |text: &'static str| {
            move |a: &[String]| match a[0] == MDUTIL {
                true => ok(text),
                false => ok(""),
            }
        };
        let on = state("/:\n\tIndexing enabled. \n");
        let (_, end, cmd) = heard(Tool::Spotlight, "nope", false, on);
        assert_eq!(end, Ok(Summary::default()));
        assert_eq!(cmd.log.lock().unwrap()[1][1..], ["-s", "/"]);
        let off = state("/:\n\tIndexing disabled.\n");
        let (_, end, _) = heard(Tool::Spotlight, "nope", false, off);
        assert!(end.unwrap_err().contains("꺼져"));
    }

    /// A command that goes on for ever ends with the page's last row, and
    /// when the page is closed.
    #[test]
    fn a_full_page_and_a_closed_one_stop_the_command() {
        let dir = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        let names = ["x1", "x2", "x3"].map(|n| at.join(n));
        names.iter().for_each(|n| std::fs::write(n, "").unwrap());
        for closed in [false, true] {
            let cmd = crate::testutil::FakeStreamCmd::new();
            let child = cmd.child();
            child.stdout(records(&names).as_bytes());
            let job = Job {
                env: Env {
                    tool: Arc::new(|| Ok(locate())),
                    cmd,
                    databases: Vec::new(),
                },
                name: Matcher::new("x;y"),
                hidden: true,
                most: if closed { 9 } else { 2 },
            };
            let (tx, rx) = mpsc::sync_channel(16);
            let cancel = Arc::new(AtomicBool::new(false));
            let kill = Arc::new(Kill::default());
            let (c, k) = (Arc::clone(&cancel), Arc::clone(&kill));
            let worker =
                std::thread::spawn(move || run(&job, &tx, &c, &k, &AtomicUsize::new(0), ()));
            let next = || rx.recv_timeout(Duration::from_secs(20)).unwrap();
            assert!(matches!(next(), Msg::Tool("plocate")));
            for _ in 0..if closed { 3 } else { 2 } {
                assert!(matches!(next(), Msg::Hit(_)));
            }
            if closed {
                cancel.store(true, Ordering::Relaxed);
                kill.close();
            }
            let Msg::Done(sum) = next() else {
                panic!("not ended")
            };
            assert_eq!((sum.capped, sum.cancelled), (!closed, closed));
            assert!(child.killed());
            worker.join().unwrap();
        }
    }

    #[test]
    fn the_age_of_the_index_is_that_of_its_newest_file() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.db"), dir.path().join("b.db"));
        std::fs::write(&a, "").unwrap();
        let now = std::fs::metadata(&a).unwrap().modified().unwrap();
        let days = |n: u64| now + Duration::from_secs(n * 86_400 + 5);
        assert_eq!(age_in_days(&[a.clone(), b.clone()], days(3)), 3);
        assert_eq!(age_in_days(std::slice::from_ref(&a), days(0)), 0);
        // written "in the future", or not known
        assert_eq!(age_in_days(&[a], now - Duration::from_secs(9)), 0);
        assert_eq!(age_in_days(&[b], days(3)), 0);
    }
}
