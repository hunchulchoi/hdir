//! HDIR-501: a file by its name anywhere on this computer, asked of the
//! index the system keeps (Spotlight on macOS, `plocate` or `locate` on
//! Linux, Windows Search on Windows) instead of walking the disk. On Windows
//! Everything is asked first when it runs ([`crate::everything`]): it knows
//! whole drives, and answers at once.
//!
//! The index is asked for more than is wanted (case aside, `?` as `*`), and
//! every answer goes through the pattern the user typed ([`Matcher`]), as in
//! a search below a folder. An index knows the past: what is gone since is
//! left out, and hidden files are when the panel does not show them.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, SystemTime};

use crate::everything::{self, No};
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
    /// The index of Windows, asked by the PowerShell at this path.
    WindowsSearch(PathBuf),
}

impl Tool {
    /// For the title of the results.
    pub fn name(&self) -> &'static str {
        match self {
            Tool::Spotlight => "Spotlight",
            Tool::Locate(p) if p.file_name().is_some_and(|n| n == "plocate") => "plocate",
            Tool::Locate(_) => "locate",
            Tool::WindowsSearch(_) => "Windows Search",
        }
    }

    /// The path that a record of the answer names.
    fn path(&self, record: Vec<u8>) -> PathBuf {
        match self {
            Tool::WindowsSearch(_) => of_item_url(&String::from_utf8_lossy(&record)).into(),
            _ => PathBuf::from(crate::platform::os_from_bytes(record)),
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
    /// Whether a folder has the mark for hidden ones that Windows has.
    pub marked: fn(&Path) -> bool,
    /// Everything, on Windows: asked before the index of the system.
    pub everything: Option<everything::Ask>,
}

impl Env {
    pub fn system() -> Env {
        Env {
            tool: Arc::new(find_tool),
            // (PowerShell writes its progress and its title on a console)
            cmd: match cfg!(windows) {
                true => Arc::new(crate::session::OffConsoleCmd),
                false => Arc::new(crate::session::SystemCmd),
            },
            databases: [
                "/var/lib/plocate/plocate.db",
                "/var/lib/mlocate/mlocate.db",
                "/var/cache/locate/locatedb",
                "/var/lib/locate/locatedb",
            ]
            .map(PathBuf::from)
            .to_vec(),
            marked: |folder| look(folder).is_some_and(|(_, marked)| marked),
            // (no test asks the one of a person's computer)
            #[cfg(all(windows, not(test)))]
            everything: Some(Arc::new(everything::ask)),
            #[cfg(not(all(windows, not(test))))]
            everything: None,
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
        // by its whole path: not one of that name in the folder of the panel
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let shell = Path::new(&windows).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        return match shell.is_file() {
            true => Ok(Tool::WindowsSearch(shell)),
            false => Err(t(
                "Windows PowerShell이 없어 색인에 물을 수 없음",
                "Windows PowerShell is not there to ask the index",
            )
            .into()),
        };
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
        Tool::WindowsSearch(shell) => {
            let words = windows_questions(&globs).join("\n");
            let script = ASK_WINDOWS.replace("{}", &crate::clipboard::base64(words.as_bytes()));
            let mut argv = vec![shell.clone().into_os_string()];
            let how = ["-NoProfile", "-NonInteractive", "-InputFormat", "None"];
            argv.extend(how.map(OsString::from));
            argv.extend(["-Command".into(), script.into()]);
            vec![argv]
        }
    }
}

/// What PowerShell runs: each question to the index, one in a line, and a NUL
/// after each answer. The questions come in base64, so that nothing typed is
/// ever read as PowerShell. Only the last one has to be answered. All goes out
/// as bytes: to name an encoding would change the code page of the console.
/// No command of PowerShell is called (`New-Object`): the first one has it look
/// through its modules (measured: 22 s on one computer, 0.3 s without).
const ASK_WINDOWS: &str = "$ErrorActionPreference='Stop';$ProgressPreference='SilentlyContinue';\
try{\
$left=1;$u=[Text.Encoding]::UTF8;$o=[Console]::OpenStandardOutput();\
$all=$u.GetString([Convert]::FromBase64String('{}')).Split([char]10);$left=$all.Length;\
$c=[Data.OleDb.OleDbConnection]::new('Provider=Search.CollatorDSO;Extended Properties=''Application=Windows'';');\
$c.Open();\
foreach($w in $all){$left--;try{\
$q=$c.CreateCommand();$q.CommandTimeout=0;$q.CommandText=$w;$r=$q.ExecuteReader();\
while($r.Read()){$b=$u.GetBytes([string]$r[0]+[char]0);$o.Write($b,0,$b.Length);$o.Flush()}\
$r.Close()}catch{if($left -eq 0){throw}}}\
exit 0}catch{\
$m=$_.Exception.GetBaseException().Message.Trim();\
[void][Reflection.Assembly]::LoadWithPartialName('System.ServiceProcess');\
try{$s=[ServiceProcess.ServiceController]::new('WSearch').Status}catch{$s='Stopped'};\
if($s -eq 'Stopped'){$m='off'};\
$b=$u.GetBytes('hdir:'+$m);[Console]::OpenStandardError().Write($b,0,$b.Length);exit 1}";

/// What the words of [`ASK_WINDOWS`] itself begin with. Others are of
/// PowerShell, in the code page of the computer.
const OURS: &str = "hdir:";

/// The questions to Windows Search for `globs`: first for the words that
/// begin a word of a name, which it answers at once, then for all (measured:
/// 0.1 s and 15 s). The display path would be shorter to read, but has the
/// translated names of folders (`C:\사용자`), which are not there.
fn windows_questions(globs: &[String]) -> Vec<String> {
    use unicode_normalization::UnicodeNormalization;
    let ask = |all: Vec<String>| {
        let any = all.join(" OR ");
        format!("SELECT System.ItemUrl FROM SystemIndex WHERE scope='file:' AND ({any})")
    };
    let quick = |g: &String| {
        // letters and digits only: nothing that ends a string (one of the
        // quotes counts as a letter)
        let words = g.split(|c: char| !c.is_alphanumeric() || SQL_MEANS.contains(c));
        let words = words.filter(|w| !w.is_empty()).map(|w| format!("\"{w}*\""));
        let words = words.collect::<Vec<_>>().join(" AND ");
        (!words.is_empty()).then(|| format!("CONTAINS(System.FileName,'{words}')"))
    };
    let whole = |g: &String| {
        // a disk may hold a name composed or in pieces
        let pieces: String = g.nfd().collect();
        let both = (pieces != *g)
            .then_some(pieces)
            .into_iter()
            .chain([g.clone()]);
        let both = both.map(|g| format!("System.FileName LIKE '{}'", for_like(&g)));
        both.collect::<Vec<_>>()
    };
    let quick: Vec<String> = globs.iter().filter_map(quick).collect();
    let first = (!quick.is_empty()).then(|| ask(quick));
    let all = ask(globs.iter().flat_map(whole).collect());
    first.into_iter().chain([all]).collect()
}

/// What means something in a `LIKE`, or ends a string: with everything that is
/// drawn like a quote, as nobody says which of them the index takes for one.
const SQL_MEANS: &str = "*%'\"[]^\\\u{b4}\u{2b9}\u{2ba}\u{2bb}\u{2bc}\u{2bd}\u{2c8}\u{2ca}\u{2cb}\
                         \u{2018}\u{2019}\u{201a}\u{201b}\u{201c}\u{201d}\u{201e}\u{201f}\
                         \u{2032}\u{2033}\u{2035}\u{ff02}\u{ff07}";

/// `glob` between the quotes of a `LIKE`: what means something there or ends
/// the string becomes the wildcard. (`_` stands for any character and stays.)
/// So does a letter that does not come back from its capital (`ß`, `ς`): the
/// index does not take the two for one.
fn for_like(glob: &str) -> String {
    with_wildcards(glob, SQL_MEANS, '%')
}

/// `glob` with the wildcard `any` for what `means` something else there, and
/// for a letter that does not come back from its capital.
pub(crate) fn with_wildcards(glob: &str, means: &str, any: char) -> String {
    let mut out = String::with_capacity(glob.len());
    for c in glob.chars() {
        let back = c.to_uppercase().flat_map(char::to_lowercase).eq([c]);
        let c = if means.contains(c) || c.is_control() || !back {
            any
        } else {
            c
        };
        if c != any || !out.ends_with(any) {
            out.push(c);
        }
    }
    out
}

/// The path of an item of the index: `file:C:/a/b`, or `file://server/share`
/// for one on another computer. (Nothing is escaped in it.)
fn of_item_url(url: &str) -> String {
    let path = url.strip_prefix("file:").unwrap_or_default();
    let below = path.trim_start_matches('/');
    let drive = matches!(below.as_bytes(), [d, b':', ..] if d.is_ascii_alphabetic());
    let path = if drive { below } else { path };
    path.replace('/', "\\")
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
            .all(|g| for_locate(g).chars().any(|c| c != '*') && !(cfg!(windows) && asks_for_all(g)))
}

/// Whether Windows Search would be asked for every file there is.
fn asks_for_all(glob: &str) -> bool {
    for_like(glob).chars().all(|c| matches!(c, '%' | '_'))
}

/// Whether a part of `path` below the root is a hidden name.
fn is_hidden(path: &Path) -> bool {
    let dotted = |c: Component| matches!(c, Component::Normal(n) if crate::platform::os_bytes(n).starts_with(b"."));
    path.components().any(dotted)
}

/// Whether a folder that `path` is in is `marked` hidden. `known`: the folders
/// looked at before.
fn is_below_marked(
    path: &Path,
    marked: fn(&Path) -> bool,
    known: &mut HashMap<PathBuf, bool>,
) -> bool {
    // (the root of a drive has the mark, and is shown)
    let mut folders = path.ancestors().skip(1).filter(|p| p.parent().is_some());
    cfg!(windows) && folders.any(|p| *known.entry(p.into()).or_insert_with(|| marked(p)))
}

/// `path` as a hit, and whether Windows has it marked as hidden; `None` when
/// nothing is there any more.
fn look(path: &Path) -> Option<(Hit, bool)> {
    let hit = |is_dir, size: Option<u64>, modified| Hit {
        rel: path.to_path_buf(),
        is_dir,
        size: size.filter(|_| !is_dir),
        modified,
        ..Hit::default()
    };
    // a marked entry: the look below could download it
    if let Some(e) = crate::cloud::listed_away(path) {
        return Some((hit(e.dir, Some(e.size), e.modified), e.attributes & 2 != 0));
    }
    match std::fs::symlink_metadata(crate::platform::exact(path)) {
        Ok(m) => Some((
            hit(m.is_dir(), Some(m.len()), m.modified().ok()),
            crate::panel::is_hidden("", &m),
        )),
        Err(e) if gone(&e) => None,
        // it is there, and says no more
        Err(_) => Some((hit(false, None, None), false)),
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
    let send = |m| deliver(tx, m, cancel, waited);
    let stopped = || kill.is_closed() || cancel.load(Ordering::Relaxed);
    let mut sum = Summary::default();
    let mut seen = Seen::default();
    if let Some(ask) = &job.env.everything {
        match ask_everything(job, ask, &send, &stopped, &mut seen, &mut sum) {
            Ok(()) => return Ok(sum),
            Err(No::Stopped) => {
                sum.cancelled = true;
                return Ok(sum);
            }
            Err(No::Away) => {}
            Err(No::Silent) => sum.everything_silent = true,
        }
    }
    let silent = sum.everything_silent;
    let said = ask_system(job, &send, kill, &stopped, seen, sum);
    said.map_err(|why| match silent {
        true => crate::tr!(
            "Everything은 답하지 못함 · {why}",
            "Everything could not answer · {why}"
        ),
        false => why,
    })
}

/// Ask Everything, part by part. What is found counts in `sum` also when the
/// answer breaks off.
fn ask_everything(
    job: &Job,
    ask: &everything::Ask,
    send: &dyn Fn(Msg) -> bool,
    stopped: &dyn Fn() -> bool,
    seen: &mut Seen,
    sum: &mut Summary,
) -> Result<(), No> {
    let text = everything::question(&job.name.globs());
    if text.is_empty() {
        send(Msg::Tool("Everything"));
        return Ok(());
    }
    let mut from = 0;
    loop {
        let page = ask(&text, from, everything::PAGE, stopped).map_err(|no| match no {
            // it was there a moment ago
            No::Away if from > 0 => No::Silent,
            no => no,
        })?;
        if from == 0 {
            // (without the rights for a drive it runs, and knows nothing)
            if page.total == 0 && ask("\"*\"", 0, 0, stopped)?.total == 0 {
                return Err(No::Silent);
            }
            send(Msg::Tool("Everything"));
        }
        for path in page.paths {
            if stopped() {
                return Err(No::Stopped);
            }
            let Some(hit) = wanted(job, path, seen, sum) else {
                continue;
            };
            if sum.found == job.most {
                sum.capped = true;
            } else if send(Msg::Hit(hit)) {
                sum.found += 1;
            } else {
                return Err(No::Stopped);
            }
            if sum.capped {
                break;
            }
        }
        from = from.saturating_add(page.count);
        let last = page.count == 0 || from >= page.total;
        if page.count > everything::AGAIN {
            from -= everything::AGAIN;
        }
        if sum.capped || last {
            // (network drives are not in it unless somebody adds them)
            sum.indexed_only = true;
            return Ok(());
        }
    }
}

/// Ask the index of the system, for what is not `seen` yet.
fn ask_system(
    job: &Job,
    send: &dyn Fn(Msg) -> bool,
    kill: &crate::follow_src::Kill,
    stopped: &dyn Fn() -> bool,
    mut seen: Seen,
    mut sum: Summary,
) -> Result<Summary, String> {
    let tool = (job.env.tool)()?;
    send(Msg::Tool(tool.name()));
    let mut answers = 0usize;
    let mut complaint = None;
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
            let path = tool.path(std::mem::take(&mut record));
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
            let err = match tool {
                Tool::WindowsSearch(_) => Some(why_not_windows(err.as_deref())),
                _ => err,
            };
            complaint = complaint.or(err);
        }
    }
    sum.cancelled = stopped();
    if let (false, Some(why)) = (sum.cancelled, complaint) {
        // (the quick answers of Windows are not all there is)
        if answers == 0 || matches!(tool, Tool::WindowsSearch(_)) {
            return Err(why);
        }
    }
    match tool {
        Tool::WindowsSearch(_) => sum.indexed_only = true,
        Tool::Spotlight if answers == 0 && !stopped() => spotlight_is_on(&*job.env.cmd)?,
        Tool::Spotlight => {}
        Tool::Locate(_) => sum.index_days = age_in_days(&job.env.databases, SystemTime::now()),
    }
    Ok(sum)
}

/// What a search has met already.
#[derive(Default)]
struct Seen {
    /// (Several patterns may find the same one.)
    answers: HashSet<PathBuf>,
    /// For [`is_below_marked`].
    folders: HashMap<PathBuf, bool>,
}

/// The answer `path` as a hit when it is one for the user.
fn wanted(job: &Job, path: PathBuf, seen: &mut Seen, sum: &mut Summary) -> Option<Hit> {
    let name = path.file_name().filter(|_| path.is_absolute())?;
    let name = name.to_string_lossy().into_owned();
    // (a pattern for folders may match a file here: told apart below)
    if !job.name.filters(&name, true) || !seen.answers.insert(path.clone()) {
        return None;
    }
    let (hit, marked) = look(&path).filter(|(h, _)| job.name.filters(&name, h.is_dir))?;
    if !job.hidden {
        let mut below = || is_below_marked(&path, job.env.marked, &mut seen.folders);
        if marked || is_hidden(&path) || below() {
            sum.hidden += 1;
            return None;
        }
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

/// Why Windows Search did not answer to the end: `said` by [`ASK_WINDOWS`], or
/// by a PowerShell that did not run it or was stopped.
fn why_not_windows(said: Option<&str>) -> String {
    match said.and_then(|s| s.strip_prefix(OURS)) {
        Some("off") => t(
            "Windows Search 서비스가 꺼져 있음 (services.msc에서 켜거나 Everything을 켜 둠)",
            "The Windows Search service does not run (see services.msc, or run Everything)",
        )
        .into(),
        Some(why) if !why.is_empty() => format!("Windows Search: {why}"),
        _ => t(
            "색인에 묻던 PowerShell이 답을 마치지 못함 (제한되었거나 멈춤)",
            "The PowerShell that asks the index did not finish (restricted or stopped)",
        )
        .into(),
    }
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
        for (all, some) in [("*'*", "*'a*"), ("*_%*", "*_1*"), ("^", "가")] {
            assert!(asks_for_all(all) && !asks_for_all(some), "{all} {some}");
        }
        // (the others have no wildcard for it)
        assert_eq!(names_something(&Matcher::new("'")), !cfg!(windows));
    }

    /// The questions in what Windows PowerShell is given.
    fn windows(text: &str) -> Vec<String> {
        use std::io::Write;
        let all = asked(&Tool::WindowsSearch("ps.exe".into()), text);
        assert_eq!(all.len(), 1, "one program for all the questions");
        let how = "ps.exe -NoProfile -NonInteractive -InputFormat None -Command";
        assert_eq!(all[0][..6], how.split(' ').collect::<Vec<_>>());
        assert_eq!(all[0].len(), 7);
        let (before, after) = ASK_WINDOWS.split_once("{}").unwrap();
        let typed = all[0][6].strip_prefix(before).unwrap();
        let typed = typed.strip_suffix(after).unwrap();
        // whatever is typed, the script holds no more than this of it
        let safe = |c: char| c.is_ascii_alphanumeric() || "+/=".contains(c);
        assert!(typed.chars().all(safe), "{typed}");
        let mut out = Vec::new();
        for four in typed.as_bytes().chunks(4) {
            const ALL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let at = |b: &u8| ALL.iter().position(|a| a == b).unwrap_or(0) as u32;
            let n = four.iter().fold(0, |n, b| (n << 6) | at(b));
            let pad = four.iter().filter(|b| **b == b'=').count();
            out.write_all(&n.to_be_bytes()[1..4 - pad]).unwrap();
        }
        let out = String::from_utf8(out).unwrap();
        out.lines().map(str::to_string).collect()
    }

    fn sql(any: &str) -> String {
        format!("SELECT System.ItemUrl FROM SystemIndex WHERE scope='file:' AND ({any})")
    }

    #[test]
    fn windows_is_asked_for_words_first_and_then_for_every_name() {
        let words = |w: &str| sql(&format!("CONTAINS(System.FileName,'{w}')"));
        let like = |l: &str| sql(&format!("System.FileName LIKE '{l}'"));
        assert_eq!(windows("Report"), [words("\"report*\""), like("%report%")]);
        assert_eq!(windows("*.toml"), [words("\"toml*\""), like("%.toml")]);
        assert_eq!(
            windows("my file?.md"),
            [
                words("\"my*\" AND \"file*\" AND \"md*\""),
                like("my file%.md")
            ]
        );
        assert_eq!(windows("--"), [like("%--%")], "no word in it");
        // several patterns are one question; a name composed or in pieces
        let (one, two) = ("가", "\u{1100}\u{1161}");
        assert_eq!(
            windows("가;b"),
            [
                sql(&format!(
                    "CONTAINS(System.FileName,'\"{one}*\"') OR CONTAINS(System.FileName,'\"b*\"')"
                )),
                sql(&format!(
                    "System.FileName LIKE '%{two}%' OR System.FileName LIKE '%{one}%' \
                     OR System.FileName LIKE '%b%'"
                )),
            ]
        );
    }

    /// What is typed ends no string and adds no question, here and in
    /// PowerShell (see [`windows`]).
    #[test]
    fn a_name_cannot_leave_the_question_to_windows() {
        for (typed, like) in [
            ("it's", "%it%s%"),
            ("a' OR 'b'='b", "%a% or %b%=%b%"),
            ("a\"b`c$(d)", "%a%b`c$(d)%"),
            ("50%_[x]^\\", "%50%_%x%"),
            ("a\nSELECT", "%a%select%"),
            ("a’b‘cʼd＇e", "%a%b%c%d%e%"),
            ("STRAẞE", "%stra%e%"),
            ("ΟΔΟΣ", "%οδο%"),
            ("ПРИВЕТ", "%привет%"),
        ] {
            let asked = windows(typed);
            assert_eq!(asked.len(), 2, "{asked:?}");
            assert_eq!(asked[1], sql(&format!("System.FileName LIKE '{like}'")));
            assert_eq!(asked[0].matches('\'').count(), 4, "{asked:?}");
            let curved = ['\u{2018}', '\u{2019}', '\u{2bc}', '\u{ff07}'];
            assert!(!asked.iter().any(|a| a.contains(curved)), "{asked:?}");
            assert_eq!(asked[1].matches('\'').count(), 4, "{asked:?}");
        }
        // every other sign that is drawn like a quote
        let quotes = "\u{b4}\u{2b9}\u{2ba}\u{2bb}\u{2bd}\u{2c8}\u{2ca}\u{2cb}\u{201a}\u{201b}\
                      \u{201c}\u{201d}\u{201e}\u{201f}\u{2032}\u{2033}\u{2035}\u{ff02}";
        for q in quotes.chars() {
            let asked = windows(&format!("a{q}b"));
            assert_eq!(asked[1], sql("System.FileName LIKE '%a%b%'"), "{q:?}");
            assert!(!asked[0].contains(q), "{asked:?}");
        }
        // other signs are part of a name
        let asked = windows("a→📁b");
        assert_eq!(asked[1], sql("System.FileName LIKE '%a→📁b%'"));
    }

    /// See [`ASK_WINDOWS`]: a command is named `Verb-Noun`.
    #[test]
    fn powershell_is_not_made_to_load_its_modules() {
        let mut parts = ASK_WINDOWS.split('-');
        let mut before = parts.next().unwrap();
        for after in parts {
            let verb = before.ends_with(|c: char| c.is_alphanumeric());
            let noun = after.starts_with(|c: char| c.is_alphanumeric());
            assert!(!(verb && noun), "{before}-{after}");
            before = after;
        }
    }

    #[test]
    fn an_item_of_windows_search_is_a_path() {
        for (url, path) in [
            (
                "file:C:/a b/보고서 100%25 #1.txt",
                r"C:\a b\보고서 100%25 #1.txt",
            ),
            ("file:///D:/x", r"D:\x"),
            ("file://server/share/x", r"\\server\share\x"),
            ("mapi://a", ""),
            ("", ""),
        ] {
            assert_eq!(of_item_url(url), path, "{url}");
        }
    }

    use crate::follow_src::Kill;
    use crate::search::MAX_RESULTS;
    use crate::session::CmdOutput;
    use crate::testutil::{FakeCmd, fail, ok};
    use std::sync::mpsc;

    /// The usual temp folder of a person on Windows is below a marked one:
    /// only the folders a test made count.
    fn marked_here(folder: &Path) -> bool {
        let temp = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let at = std::fs::canonicalize(folder).unwrap();
        at != temp && at.starts_with(temp) && (Env::system().marked)(folder)
    }

    type Heard = (Vec<Hit>, Result<Summary, String>, Arc<FakeCmd>);

    /// What the page hears of a search with these answers of the index.
    fn heard(
        tool: Tool,
        text: &str,
        hidden: bool,
        answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static,
    ) -> Heard {
        let (hits, end, cmd, _) = heard_with(None, tool, text, hidden, answer);
        (hits, end, cmd)
    }

    /// The same with Everything there, and what the title named in turn.
    fn heard_with(
        everything: Option<everything::Ask>,
        tool: Tool,
        text: &str,
        hidden: bool,
        answer: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static,
    ) -> (
        Vec<Hit>,
        Result<Summary, String>,
        Arc<FakeCmd>,
        Vec<&'static str>,
    ) {
        let cmd = FakeCmd::new(answer);
        let job = Job {
            env: Env {
                tool: Arc::new(move || Ok(tool.clone())),
                cmd: Arc::<FakeCmd>::clone(&cmd),
                databases: Vec::new(),
                marked: marked_here,
                everything,
            },
            name: Matcher::new(text),
            hidden,
            most: MAX_RESULTS,
        };
        let (tx, rx) = mpsc::sync_channel(MAX_RESULTS + 8);
        let (cancel, kill) = (AtomicBool::new(false), Kill::default());
        run(&job, &tx, &cancel, &kill, &AtomicUsize::new(0), ());
        drop(tx);
        let (mut hits, mut tools) = (Vec::new(), Vec::new());
        let mut end = None;
        for msg in rx {
            match msg {
                Msg::Hit(h) => hits.push(h),
                Msg::Done(s) => end = Some(Ok(s)),
                Msg::Failed(e) => end = Some(Err(e)),
                Msg::Tool(t) => tools.push(t),
            }
        }
        (hits, end.expect("no end"), cmd, tools)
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

    #[test]
    fn windows_search_says_what_it_covers_and_why_it_does_not_answer() {
        let shell = || Tool::WindowsSearch("ps.exe".into());
        let (_, end, _) = heard(shell(), "nope", false, |_| ok(""));
        assert!(end.unwrap().indexed_only);
        for (said, why) in [
            (&b"hdir:off"[..], "서비스가 꺼져 있음"),
            (b"hdir:broke off\r\nmore", "Windows Search: broke off"),
            // stopped by somebody, or refused in the code page of Korea
            (b"", "PowerShell이 답을 마치지 못함"),
            (b"\xb0\xc5\xba\xce", "PowerShell이 답을 마치지 못함"),
        ] {
            // its quick answers alone are not the whole answer
            let (_, end, _) = heard(shell(), "a", false, move |_| CmdOutput {
                code: Some(1),
                stdout: b"file:C:/nope/a\0".to_vec(),
                stderr: said.to_vec(),
            });
            let end = end.unwrap_err();
            assert!(end.contains(why), "{end}");
        }
    }

    use crate::everything::Page;

    /// Everything with `names` in its index, `at_once` in one answer, and all
    /// it was asked. After `until` answers it says no more.
    fn knows(names: Vec<PathBuf>, at_once: usize, until: usize) -> (everything::Ask, Asked) {
        let log = Asked::default();
        let asked = Arc::clone(&log);
        let ask = move |text: &str, from: u32, most: u32, _: &dyn Fn() -> bool| {
            let mut asked = asked.lock().unwrap();
            asked.push((text.to_string(), from));
            if asked.len() > until {
                return Err(No::Silent);
            }
            let most = at_once.min(most as usize);
            let paths: Vec<_> = (names.iter().skip(from as usize).take(most).cloned()).collect();
            Ok(Page {
                total: names.len() as u32,
                count: paths.len() as u32,
                paths,
            })
        };
        (Arc::new(ask), log)
    }

    type Asked = Arc<std::sync::Mutex<Vec<(String, u32)>>>;

    fn windows_search() -> Tool {
        Tool::WindowsSearch("ps.exe".into())
    }

    #[test]
    fn everything_is_asked_before_the_index_of_windows() {
        let dir = tempfile::Builder::new().prefix("w").tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(at.join(".x")).unwrap();
        for f in ["ab 1", "ab 2", ".x/ab 3", "other"] {
            std::fs::write(at.join(f), "").unwrap();
        }
        // in parts, with one that is gone, one no pattern names, and a drive
        let names = ["ab 1", "gone ab", "other", ".x/ab 3", "ab 2"].map(|f| at.join(f));
        let names: Vec<PathBuf> = names.into_iter().chain(["C:".into()]).collect();
        let (ask, asked) = knows(names, 2, usize::MAX);
        let (hits, end, cmd, tools) =
            heard_with(Some(ask), windows_search(), "ab", false, |_| fail(1, ""));
        let shown: Vec<_> = hits.iter().map(|h| h.rel.clone()).collect();
        assert_eq!(shown, [at.join("ab 1"), at.join("ab 2")]);
        let sum = end.unwrap();
        assert_eq!((sum.found, sum.hidden, sum.capped), (2, 1, false));
        assert!(sum.indexed_only && !sum.everything_silent);
        assert_eq!(tools, ["Everything"]);
        assert!(cmd.log.lock().unwrap().is_empty(), "no other index");
        let all = [0, 2, 4].map(|n| ("\"*ab*\"".to_string(), n));
        assert_eq!(*asked.lock().unwrap(), all);
    }

    /// It does not run, is loading, or knows no file at all (without the
    /// rights for a drive): the index of the system answers, and that is told.
    #[test]
    fn the_index_of_the_system_answers_when_everything_does_not() {
        let dir = tempfile::Builder::new().prefix("w").tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(at.join("ab"), "").unwrap();
        std::fs::write(at.join("ab 2"), "").unwrap();
        // (the answers of `locate` are paths of any computer)
        let said = records(&[at.join("ab"), at.join("ab 2")]);
        let no = |why: No| -> everything::Ask { Arc::new(move |_, _, _, _| Err(why)) };
        let (empty, _) = knows(Vec::new(), 9, 9);
        // (it knows of three names, and ends after the first)
        let (half, _) = knows(vec![at.join("ab"); 3], 1, 1);
        // (and here it is closed after the first)
        let (one, _) = knows(vec![at.join("ab"); 3], 1, 9);
        let closed: everything::Ask = Arc::new(move |t, from, n, stop| match from {
            0 => one(t, from, n, stop),
            _ => Err(No::Away),
        });
        for (ask, silent, before) in [
            (closed, true, 1),
            (no(No::Away), false, 0),
            (no(No::Silent), true, 0),
            (empty, true, 0),
            (half, true, 1),
        ] {
            let all = said.clone();
            let (hits, end, _, tools) =
                heard_with(Some(ask), locate(), "ab", true, move |_| ok(&all));
            let sum = end.unwrap();
            assert_eq!((hits.len(), sum.found), (2, 2), "each once");
            assert_eq!(sum.everything_silent, silent);
            assert_eq!(tools.len(), 1 + before, "{tools:?}");
            assert_eq!(tools.last(), Some(&"plocate"));
        }
        // and when that one does not answer either
        let off = |_: &[String]| fail(1, "hdir:off");
        let (_, end, _, _) = heard_with(Some(no(No::Silent)), windows_search(), "a", true, off);
        let why = end.unwrap_err();
        assert!(why.contains("Everything은 답하지 못함"), "{why}");
        assert!(why.contains("서비스가 꺼져 있음"), "{why}");
        let (_, end, _, _) = heard_with(Some(no(No::Away)), windows_search(), "a", true, off);
        let why = end.unwrap_err();
        assert!(
            !why.contains("답하지 못함") && why.contains("Everything을 켜"),
            "{why}"
        );
    }

    /// Between two parts files come and go, and the places in the list move.
    #[test]
    fn a_name_is_not_missed_when_the_list_gets_shorter() {
        let dir = tempfile::Builder::new().prefix("w").tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        let page = everything::PAGE as usize;
        let mut names: Vec<_> = (0..page + 50).map(|n| at.join(format!("x{n}"))).collect();
        let kept = names[page + 2].clone();
        // (in the end of the first part, which is asked for again)
        let twice = names[page - 20].clone();
        std::fs::write(&kept, "").unwrap();
        std::fs::write(&twice, "").unwrap();
        let (before, _) = knows(names.clone(), page, 9);
        names.drain(..5);
        let (after, asked) = knows(names, page, 9);
        let ask: everything::Ask = Arc::new(move |t, from, n, stop| match from {
            0 => before(t, from, n, stop),
            _ => after(t, from, n, stop),
        });
        let (hits, end, ..) = heard_with(Some(ask), locate(), "x", true, |_| fail(1, ""));
        assert_eq!(
            hits.iter().map(|h| &h.rel).collect::<Vec<_>>(),
            [&twice, &kept]
        );
        assert_eq!(end.unwrap().found, 2);
        let asked: Vec<u32> = asked.lock().unwrap().iter().map(|a| a.1).collect();
        assert_eq!(asked, [everything::PAGE - everything::AGAIN], "and it ends");
    }

    #[test]
    fn what_no_name_can_have_is_not_asked() {
        let ask: everything::Ask = Arc::new(|_, _, _, _| panic!("asked"));
        let none = |_: &[String]| fail(1, "");
        let (hits, end, _, tools) = heard_with(Some(ask), locate(), "//", true, none);
        assert_eq!((hits.len(), end.unwrap().found), (0, 0));
        assert_eq!(tools, ["Everything"]);
    }

    #[test]
    fn a_full_page_or_a_closed_one_asks_everything_no_more() {
        let dir = tempfile::tempdir().unwrap();
        let at = std::fs::canonicalize(dir.path()).unwrap();
        let names: Vec<_> = (0..6).map(|n| at.join(format!("x{n}"))).collect();
        names.iter().for_each(|n| std::fs::write(n, "").unwrap());
        for closed in [false, true] {
            let kill = Arc::new(Kill::default());
            let (ask, asked) = knows(names.clone(), 2, 9);
            let k = Arc::clone(&kill);
            let ask: everything::Ask = Arc::new(move |t, from, n, stop| {
                if closed && from == 2 {
                    k.close();
                    assert!(stop(), "it is told of the end");
                    return Err(No::Stopped);
                }
                ask(t, from, n, stop)
            });
            let job = Job {
                env: Env {
                    tool: Arc::new(|| panic!("no other index is asked")),
                    cmd: FakeCmd::new(|_| ok("")),
                    databases: Vec::new(),
                    marked: marked_here,
                    everything: Some(ask),
                },
                name: Matcher::new("x"),
                hidden: true,
                most: 3,
            };
            let (tx, rx) = mpsc::sync_channel(16);
            let cancel = AtomicBool::new(false);
            run(&job, &tx, &cancel, &kill, &AtomicUsize::new(0), ());
            drop(tx);
            let mut all: Vec<Msg> = rx.iter().collect();
            let Some(Msg::Done(sum)) = all.pop() else {
                panic!("not ended")
            };
            assert_eq!((sum.capped, sum.cancelled), (!closed, closed));
            assert_eq!(
                all.len(),
                1 + if closed { 2 } else { 3 },
                "a title and hits"
            );
            assert_eq!(asked.lock().unwrap().len(), if closed { 1 } else { 2 });
        }
    }

    /// By hand, with an Everything that `scripts/everything_trial.ps1` starts
    /// and that knows only the folder in `HDIR_EVERYTHING_DIR`: it finds what
    /// a look into that folder does.
    #[cfg(windows)]
    #[ignore = "needs an Everything started for it"]
    #[test]
    fn a_real_everything_finds_what_is_there() {
        let dir = PathBuf::from(std::env::var_os("HDIR_EVERYTHING_DIR").expect("the folder"));
        let there = std::fs::read_dir(&dir).unwrap();
        let there: Vec<_> = there.map(|e| e.unwrap().path()).collect();
        // (it has just been started)
        let began = std::time::Instant::now();
        let knows = || everything::ask("\"*\"", 0, 0, &|| false).map_or(0, |p| p.total as usize);
        while knows() <= there.len() {
            assert!(began.elapsed() < Duration::from_secs(60), "{}", knows());
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(there.len() > 20, "the files of the script");
        let asked = "a b;it's;50% off;a(1);a[1];x;é;straße;STRAẞE;-dash;!bang;.dot;#1;&amp;\
                     =;regexx;가;가나;οδος;ΟΔΟΣ;привет;ist;İst;→📁b;quot;{;+;^;$;@;`;AbC;*.txt;\
                     a?b.txt;\u{201c}q;,;folder/;*f*/;nothing like it;|;\";%TEMP%;ext:txt";
        for typed in asked.split(';').chain(["a b;*x.txt", "é*;ä*", "c:\\a"]) {
            let name = Matcher::new(typed);
            if !names_something(&name) {
                println!("{typed:?}: not asked");
                continue;
            }
            let job = Job {
                env: Env {
                    tool: Arc::new(|| Err("Everything was not enough".into())),
                    cmd: FakeCmd::new(|_| fail(1, "")),
                    databases: Vec::new(),
                    marked: |_| false,
                    everything: Some(Arc::new(everything::ask)),
                },
                name: Matcher::new(typed),
                hidden: true,
                most: MAX_RESULTS,
            };
            let (tx, rx) = mpsc::sync_channel(MAX_RESULTS + 8);
            let (cancel, kill) = (AtomicBool::new(false), Kill::default());
            let began = std::time::Instant::now();
            run(&job, &tx, &cancel, &kill, &AtomicUsize::new(0), ());
            let took = began.elapsed();
            drop(tx);
            let mut hits = HashSet::new();
            for msg in rx {
                match msg {
                    Msg::Hit(h) => drop(hits.insert(h.rel)),
                    Msg::Failed(why) => panic!("{typed}: {why}"),
                    Msg::Done(sum) => assert!(!sum.everything_silent, "{typed}"),
                    Msg::Tool(t) => assert_eq!(t, "Everything"),
                }
            }
            // (the folder itself is in the index too)
            hits.retain(|h| h.parent() == Some(&dir));
            let fits = |p: &&PathBuf| {
                let n = p.file_name().unwrap().to_string_lossy();
                name.filters(&n, p.is_dir())
            };
            let want: HashSet<_> = there.iter().filter(fits).cloned().collect();
            println!("{typed:?}: {} in {took:?}", want.len());
            assert_eq!(hits, want, "{typed}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn what_windows_marks_hidden_is_counted_and_not_shown() {
        use std::os::windows::ffi::OsStrExt;
        let dir = tempfile::Builder::new().prefix("w").tempdir().unwrap();
        let hide = |p: &Path| {
            let wide: Vec<u16> = p.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: a string that ends with 0
            let done = unsafe {
                windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(wide.as_ptr(), 2)
            };
            assert_ne!(done, 0);
        };
        let at = |n: &str| dir.path().join(n);
        std::fs::create_dir(at("in")).unwrap();
        for f in ["a1", "a2", "in/a3"] {
            std::fs::write(at(f), "").unwrap();
        }
        hide(&at("a2"));
        hide(&at("in"));
        let said: String = ["a1", "a2", "in/a3"]
            .map(|f| format!("file:{}\0", at(f).display()).replace('\\', "/"))
            .concat();
        let shell = || Tool::WindowsSearch("ps.exe".into());
        let all = said.clone();
        let (hits, end, _) = heard(shell(), "a?", false, move |_| ok(&all));
        let shown: Vec<_> = hits.iter().map(|h| h.rel.clone()).collect();
        assert_eq!((shown, end.unwrap().hidden), (vec![at("a1")], 2));
        let (hits, end, _) = heard(shell(), "a?", true, move |_| ok(&said));
        assert_eq!((hits.len(), end.unwrap().hidden), (3, 0));
        // the root of a drive is marked, and what is in it is not hidden
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let marked = Env::system().marked;
        assert!(!is_below_marked(&system, marked, &mut HashMap::new()));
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
                    marked: marked_here,
                    everything: None,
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
