//! The `sync` step of a recipe (HDIR-572, docs/recipes.md §9): the content of
//! a folder made the same on the server by rsync. What it would do is counted
//! first, and nothing is deleted there that the person was not told of.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::i18n::t;
use crate::platform::remote_bytes;
use crate::recipe_exec::{Hands, Output, Went};
use crate::remote::{batches, sh_quote};
use crate::rsync::{self, BuildError, RemoteArgsMode, RunOutcome};
use crate::session::{SessionError, cancelled_msg};

/// More than this is not deleted in one go.
pub const MOST: usize = 20_000;

/// So many are deleted by one command: when it is ended on the way, what it
/// did is not known.
const AT_ONCE: usize = 200;

/// How many of the new and changed ones are named.
const FEW: usize = 5;

/// The step with its values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sync {
    /// Below the base of the recipe.
    pub from: OsString,
    /// An absolute path on the server.
    pub to: OsString,
    pub delete: bool,
}

/// Why it cannot be counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum No {
    /// Something of this computer that a step before may put right.
    Here(String),
    /// The same of the server.
    There(String),
    Never(String),
}

impl No {
    pub fn why(self) -> String {
        match self {
            No::Here(why) | No::There(why) | No::Never(why) => why,
        }
    }
}

/// What rsync would do.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Counts {
    pub new: usize,
    pub changed: usize,
    /// Of the files that are sent.
    pub bytes: u64,
    /// The first of the new and changed ones.
    pub some: Vec<Vec<u8>>,
    /// All that is deleted on the server, folders with a `/` at the end.
    pub gone: Vec<Vec<u8>>,
    /// What of the server gives way to something of another kind: a link or a
    /// file where a folder comes, say. rsync does not say so.
    pub replaced: Vec<Vec<u8>>,
}

impl Counts {
    /// All that the server loses: the person has to agree to each of it.
    pub fn lost(&self) -> impl Iterator<Item = &Vec<u8>> {
        self.gone.iter().chain(&self.replaced)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum What {
    New,
    Changed,
    Gone,
}

/// How rsync is asked to name what it does: what, how long, the name.
const FORMAT: &str = "--out-format=@@%i|%l|%n";

/// What a line of rsync says of one item; `None`: it says something else.
fn said(line: &[u8]) -> Option<(What, u64, Vec<u8>)> {
    const GONE: &[u8] = b"*deleting";
    let name = rsync::unescape_rsync_bytes;
    let Some(line) = line.strip_prefix(b"@@") else {
        // openrsync has one form for these, whatever it was asked for
        let gone = line.strip_prefix(GONE)?.strip_prefix(b" ")?;
        return Some((What::Gone, 0, name(gone)));
    };
    let mut parts = line.splitn(3, |b| *b == b'|');
    let (how, len, of) = (parts.next()?.trim_ascii_end(), parts.next()?, parts.next()?);
    if how == GONE {
        return Some((What::Gone, 0, name(of)));
    }
    // `<f.st...`: sent, `cL+++++`: made there; `.d..t...`: only looked at
    let sent = matches!(how.first(), Some(b'<' | b'>'));
    if of == b"./" || !(sent || how.starts_with(b"c") || how.starts_with(b"h")) {
        return None;
    }
    let len = std::str::from_utf8(len).ok()?.trim().parse().unwrap_or(0);
    let is_new = how.get(2..).is_some_and(|how| how.starts_with(b"+"));
    let what = if is_new { What::New } else { What::Changed };
    Some((what, if sent { len } else { 0 }, name(of)))
}

/// Take in one line that rsync wrote.
fn read(line: &[u8], into: &mut Counts) {
    let Some((what, len, name)) = said(line) else {
        return;
    };
    match what {
        What::Gone => return into.gone.push(name),
        What::New => into.new += 1,
        What::Changed => into.changed += 1,
    }
    into.bytes += len;
    if into.some.len() < FEW {
        into.some.push(name);
    }
}

/// Of the `new` names those that something may stand in the way of: what is
/// in a new folder comes into an empty one.
fn tops(new: &[Vec<u8>]) -> Vec<&[u8]> {
    let folders: HashSet<&[u8]> = new
        .iter()
        .map(Vec::as_slice)
        .filter(|n| n.ends_with(b"/"))
        .collect();
    let in_new = |name: &[u8]| {
        let end = name.len().saturating_sub(1);
        let above = name[..end].iter().rposition(|b| *b == b'/');
        above.is_some_and(|at| folders.contains(&name[..=at]))
    };
    new.iter()
        .map(Vec::as_slice)
        .filter(|n| !in_new(n))
        .collect()
}

/// Whether what is in `path` of the server may be deleted: not `/`, nothing
/// directly below it, not the home folder nor what that is in.
pub fn may_delete(path: &[u8], home: &[u8]) -> bool {
    fn names(path: &[u8]) -> Vec<&[u8]> {
        let all = path.split(|b| *b == b'/');
        all.filter(|n| !n.is_empty() && *n != b".").collect()
    }
    let (at, home) = (names(path), names(home));
    path.starts_with(b"/")
        && at.len() >= 2
        && !at.contains(&&b".."[..])
        && (home.is_empty() || !home.starts_with(&at))
}

/// What stands at the path on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
struct There {
    kind: Kind,
    /// Without links; empty: it is not a folder that can be entered.
    real: Vec<u8>,
    home: Vec<u8>,
    /// The first line of `rsync --version`.
    rsync: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Folder,
    /// A folder that the user there cannot enter.
    Closed,
    /// Not there, but the folder it belongs into is.
    New,
    NoParent,
    Other,
}

/// Prints what [`there`] reads. (A path comes straight from `pwd`: a `$(…)`
/// would lose a line break at its end, and name another folder.)
fn there_cmd(to: &[u8]) -> Vec<u8> {
    let mut s = b"t=".to_vec();
    s.extend_from_slice(&sh_quote(to));
    s.extend_from_slice(
        b"; k=none; printf '.\\0'; \
if [ -d \"$t\" ]; then k=folder; (cd \"$t\" 2>/dev/null && pwd -P) || k=closed; \
elif [ -e \"$t\" ] || [ -L \"$t\" ]; then k=other; \
elif [ -d \"$(dirname \"$t\")\" ]; then k=new; fi; \
printf '\\0%s\\0' \"$k\"; (cd 2>/dev/null && pwd -P) || printf '%s\\n' \"$HOME\"; \
printf '\\0%s\\0' \"$(rsync --version 2>/dev/null | head -n 1)\"",
    );
    s
}

fn there(out: &[u8]) -> Option<There> {
    let parts: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    let [b".", real, kind, home, rsync, b""] = parts[..] else {
        return None;
    };
    let line = |path: &[u8]| path.strip_suffix(b"\n").unwrap_or(path).to_vec();
    let kind = match kind {
        b"folder" if real.starts_with(b"/") => Kind::Folder,
        b"closed" => Kind::Closed,
        b"new" => Kind::New,
        b"none" => Kind::NoParent,
        b"other" => Kind::Other,
        _ => return None,
    };
    Some(There {
        kind,
        real: line(real),
        home: line(home),
        rsync: String::from_utf8_lossy(rsync).into_owned(),
    })
}

/// What is done in a folder of the server with names: `all` once with them as
/// `"$@"`, then `each` for every `$n`. `$a` is empty and `$r` 0 at first; with
/// another `$r` at the end it has failed.
struct Work {
    all: &'static str,
    each: &'static str,
}

/// The command for `work` in `folder` (two names with a NUL between them come
/// one after the other); a dot at the end of what it prints says that it got
/// there.
fn for_each(folder: &[u8], names: &[&[u8]], work: &Work) -> Vec<u8> {
    let mut s = b"cd ".to_vec();
    s.extend_from_slice(&sh_quote(folder));
    s.extend_from_slice(b" || exit 1; a=; r=0; set --");
    for name in names.iter().flat_map(|n| n.split(|b| *b == 0)) {
        s.push(b' ');
        // (no name is an option, nor a link that is followed)
        let name = name.strip_suffix(b"/").unwrap_or(name);
        s.extend_from_slice(&sh_quote(&[b"./", name].concat()));
    }
    s.extend_from_slice(b"; ");
    s.extend_from_slice(work.all.as_bytes());
    s.extend_from_slice(b" for n in \"$@\"; do ");
    s.extend_from_slice(work.each.as_bytes());
    s.extend_from_slice(b" done; [ \"$r\" = 0 ] || exit 1; printf '.\\0'");
    s
}

/// Do `work` for all the `names`: what it printed, also when it did not get to
/// the end.
fn done_there(
    to: &Path,
    names: &[&[u8]],
    work: &Work,
    hands: &Hands,
    cancel: &AtomicBool,
) -> (Vec<Vec<u8>>, Result<(), String>) {
    let folder = remote_bytes(to.as_os_str());
    let mut all = Vec::new();
    for some in batches(names, |names| for_each(&folder, names, work)) {
        let cmd = for_each(&folder, &some, work);
        let out = hands.session.exec_cancellable(&cmd, cancel);
        let ended = cancel.load(Ordering::Relaxed);
        let out = match out {
            Ok(out) => out,
            Err(_) if ended => return (all, Err(cancelled_msg().into())),
            Err(e) => return (all, Err(e.message())),
        };
        let mut said: Vec<Vec<u8>> = out.stdout.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
        // (what stands after the last end is no whole name)
        said.pop();
        let whole = out.code == Some(0) && said.pop().is_some_and(|dot| dot == b".");
        all.extend(said);
        if ended {
            return (all, Err(cancelled_msg().into()));
        }
        if !whole {
            return (
                all,
                Err(crate::session::first_line(&out.stderr, unreadable())),
            );
        }
    }
    (all, Ok(()))
}

fn unreadable() -> &'static str {
    t(
        "서버의 답을 읽을 수 없음",
        "the server's answer cannot be read",
    )
}

/// A name as a disk that tells neither upper from lower case nor the two ways
/// to write 한 has it (macOS).
fn folded(name: &[u8]) -> String {
    use unicode_normalization::UnicodeNormalization;
    let name = name.strip_suffix(b"/").unwrap_or(name);
    String::from_utf8_lossy(name)
        .nfc()
        .collect::<String>()
        .to_lowercase()
}

/// What of `gone` is, on the server, the same file as something that is sent:
/// rsync goes by the names and would delete what it has just written.
fn same(
    r: &Ready,
    gone: &[Vec<u8>],
    hands: &Hands,
    cancel: &AtomicBool,
) -> Result<HashSet<Vec<u8>>, No> {
    // (`-ef` follows links; when it is not known to this shell, it stays)
    const WORK: Work = Work {
        all: "",
        each: "if [ -z \"$a\" ]; then a=$n; continue; fi; \
i() { ls -di \"$1\" | sed 's/^ *//; s/ .*//; q'; }; \
if [ -L \"$a\" ] && [ -L \"$n\" ]; then [ \"$(i \"$a\")\" != \"$(i \"$n\")\" ]; \
elif [ -L \"$a\" ] || [ -L \"$n\" ]; then :; else [ ! \"$a\" -ef \"$n\" ]; fi \
|| printf '%s\\0' \"$a\"; a=;",
    };
    let mut by_fold: HashMap<String, Vec<&[u8]>> = HashMap::new();
    for name in gone {
        by_fold.entry(folded(name)).or_default().push(name);
    }
    let mut pairs = Vec::new();
    let mut folders = vec![PathBuf::new()];
    while let Some(folder) = folders.pop() {
        if by_fold.is_empty() {
            break;
        }
        let at = r.from.join(&folder);
        let failed = |e: std::io::Error| {
            let p = shown(&at);
            No::Here(crate::tr!(
                "{p}: 읽을 수 없음: {e}",
                "{p}: cannot be read: {e}"
            ))
        };
        for entry in std::fs::read_dir(&at).map_err(failed)? {
            if cancel.load(Ordering::Relaxed) {
                return Err(No::Never(cancelled_msg().into()));
            }
            let entry = entry.map_err(failed)?;
            let name = folder.join(entry.file_name());
            let sent = remote_bytes(name.as_os_str());
            for other in by_fold.get(&folded(&sent)).into_iter().flatten() {
                pairs.push([other.strip_suffix(b"/").unwrap_or(other), &sent[..]].join(&0));
            }
            if entry.file_type().map_err(failed)?.is_dir() {
                folders.push(name);
            }
        }
    }
    let pairs: Vec<&[u8]> = pairs.iter().map(Vec::as_slice).collect();
    let (said, end) = done_there(&r.to, &pairs, &WORK, hands, cancel);
    end.map_err(No::There)?;
    let name = |n: &Vec<u8>| n.strip_prefix(b"./").map(<[u8]>::to_vec);
    Ok(said.iter().filter_map(name).collect())
}

/// What of `new` has the place of something on the server.
fn replaced(
    to: &Path,
    new: &[Vec<u8>],
    hands: &Hands,
    cancel: &AtomicBool,
) -> Result<Vec<Vec<u8>>, No> {
    const WORK: Work = Work {
        all: "",
        each: "if [ -L \"$n\" ]; then k=l; elif [ -d \"$n\" ]; then k=d; \
elif [ -e \"$n\" ]; then k=f; else continue; fi; printf '%s%s\\0' \"$k\" \"$n\";",
    };
    let folders: HashSet<&[u8]> = new.iter().filter_map(|n| n.strip_suffix(b"/")).collect();
    let mut all = Vec::new();
    let (said, end) = done_there(to, &tops(new), &WORK, hands, cancel);
    end.map_err(No::There)?;
    for said in said {
        let (kind, name) = match &said[..] {
            [kind @ (b'l' | b'd' | b'f'), b'.', b'/', name @ ..] => (*kind, name),
            _ => return Err(No::There(unreadable().into())),
        };
        match (kind, folders.contains(name)) {
            // (made there since it was counted)
            (b'd', true) => {}
            (b'd', false) => {
                let name = crate::compare_view::sanitize(&String::from_utf8_lossy(name));
                return Err(No::There(crate::tr!(
                    "서버에서는 폴더인데 보낼 것은 아님: {name} (서버의 폴더를 먼저 옮기거나 지워야 함)",
                    "a folder on the server, but not here: {name} (move or delete that one first)"
                )));
            }
            _ => all.push(name.to_vec()),
        }
    }
    Ok(all)
}

fn shown(path: &Path) -> String {
    crate::compare_view::sanitize(&crate::platform::shown(path))
}

/// The folder to send, with no link in it. `inside`: it has to be below
/// `base`, also where links lead.
fn folder(base: &Path, inside: bool, from: &OsStr) -> Result<PathBuf, String> {
    let at = base.join(from);
    let real = |p: &Path| {
        std::fs::canonicalize(p).map_err(|e| {
            let p = shown(p);
            crate::tr!("{p}: 읽을 수 없음: {e}", "{p}: cannot be read: {e}")
        })
    };
    let to = real(&at)?;
    let p = shown(&at);
    if !to.is_dir() {
        return Err(crate::tr!("폴더가 아님: {p}", "not a folder: {p}"));
    }
    if inside && !to.starts_with(real(base)?) {
        return Err(crate::tr!(
            "링크를 따라가면 레시피의 폴더 밖임: {p}",
            "a link leads out of the recipe's folder: {p}"
        ));
    }
    Ok(to)
}

/// Whether there is a file anywhere in `dir`. What only marks a folder is none.
fn has_a_file(dir: &Path, cancel: &AtomicBool) -> Result<bool, String> {
    let mut left = vec![dir.to_path_buf()];
    while let Some(dir) = left.pop() {
        let failed = |e: std::io::Error| {
            let p = shown(&dir);
            crate::tr!("{p}: 읽을 수 없음: {e}", "{p}: cannot be read: {e}")
        };
        for entry in std::fs::read_dir(&dir).map_err(failed)? {
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled_msg().into());
            }
            let entry = entry.map_err(failed)?;
            let kind = entry.file_type().map_err(failed)?;
            let marks = [".DS_Store", ".gitkeep"];
            if kind.is_file() && !marks.iter().any(|m| entry.file_name() == *m) {
                return Ok(true);
            }
            if kind.is_dir() {
                left.push(entry.path());
            }
        }
    }
    Ok(false)
}

/// What rsync is given, after both ends were looked at.
struct Ready {
    from: PathBuf,
    to: PathBuf,
    /// Nothing is there yet.
    new: bool,
    mode: RemoteArgsMode,
}

fn ready(step: &Sync, hands: &Hands, cancel: &AtomicBool) -> Result<Ready, No> {
    if cfg!(windows) {
        let why = t(
            "Windows에서는 쓸 수 없음 (rsync가 필요함)",
            "not on Windows (it needs rsync)",
        );
        return Err(No::Never(why.into()));
    }
    let from = folder(&hands.base, hands.of_folder, &step.from).map_err(No::Here)?;
    if step.delete && !has_a_file(&from, cancel).map_err(No::Here)? {
        let why = t(
            "보낼 폴더에 파일이 없어 하지 않음 (delete가 서버를 비우게 됨)",
            "there is no file in the folder: with delete it would empty the one on the server",
        );
        return Err(No::Here(why.into()));
    }
    let Some(own) = rsync::probe_local_version(&hands.rsync) else {
        let why = t(
            "이 컴퓨터에 rsync가 없음",
            "there is no rsync on this computer",
        );
        return Err(No::Never(why.into()));
    };
    let high = || {
        let why = t(
            "delete를 쓸 수 없는 폴더 (/, 그 바로 아래, 홈과 그 위)",
            "no delete in this folder (/, directly below it, the home folder and what it is in)",
        );
        No::Never(why.into())
    };
    let to = remote_bytes(&step.to);
    if step.delete && !may_delete(&to, b"") {
        return Err(high());
    }
    let out = hands.session.exec(&there_cmd(&to));
    let it = there(&out.map_err(|e| No::There(e.message()))?.stdout);
    let it = it.ok_or_else(|| No::There(unreadable().into()))?;
    if it.rsync.is_empty() {
        let why = t("서버에 rsync가 없음", "there is no rsync on the server");
        return Err(No::Never(why.into()));
    }
    let to = shown(Path::new(&step.to));
    let to = match it.kind {
        Kind::Folder if step.delete && !may_delete(&it.real, &it.home) => return Err(high()),
        Kind::Folder => crate::platform::os_from_bytes(it.real),
        Kind::New => step.to.clone(),
        Kind::Closed => {
            return Err(No::There(crate::tr!(
                "서버에서 들어갈 수 없는 폴더: {to}",
                "the folder on the server cannot be entered: {to}"
            )));
        }
        Kind::NoParent => {
            return Err(No::There(crate::tr!(
                "서버에 그 위의 폴더가 없음: {to}",
                "the server has no folder to make it in: {to}"
            )));
        }
        Kind::Other => {
            return Err(No::There(crate::tr!(
                "서버에서 폴더가 아님: {to}",
                "not a folder on the server: {to}"
            )));
        }
    };
    Ok(Ready {
        from,
        to: to.into(),
        new: it.kind == Kind::New,
        mode: rsync::choose_args_mode(own, rsync::parse_rsync_version(&it.rsync)),
    })
}

enum How {
    /// Nothing is changed.
    Count { delete: bool },
    /// rsync is never told to delete: it would go by what stands there when it
    /// gets to it, not by what the person was shown (see [`delete`]).
    Send,
}

fn argv(r: &Ready, hands: &Hands, how: &How) -> Result<Vec<OsString>, No> {
    let refused = |e: BuildError| match e {
        // (what a copy would be sent without rsync for)
        BuildError::Fallback(_) => {
            let to = shown(&r.to);
            No::Never(crate::tr!(
                "rsync에 넘길 수 없는 글자가 있는 경로: {to}",
                "the path has letters that rsync cannot be given: {to}"
            ))
        }
        BuildError::Invalid(why) => No::Never(why),
    };
    let mut args: Vec<OsString> = ["-rltz", "-O", "--safe-links", FORMAT]
        .map(OsString::from)
        .to_vec();
    match r.mode {
        RemoteArgsMode::ProtectArgs => args.push("-s".into()),
        RemoteArgsMode::OldArgs {
            pass_old_args_flag: true,
        } => args.push("--old-args".into()),
        RemoteArgsMode::OldArgs { .. } => {}
    }
    if let How::Count { delete } = how {
        args.push("-n".into());
        if *delete {
            args.push("--delete-after".into());
        }
    }
    let target = &hands.session.target;
    args.push("-e".into());
    args.push(rsync::ssh_rsh_command(target).map_err(refused)?.into());
    args.push("--".into());
    let mut from = r.from.clone().into_os_string();
    from.push("/");
    args.push(from);
    args.push(rsync::remote_operand(&target.host, &r.to, true, r.mode).map_err(refused)?);
    Ok(args)
}

fn counted(r: &Ready, delete: bool, hands: &Hands, cancel: &AtomicBool) -> Result<Counts, No> {
    let args = argv(r, hands, &How::Count { delete })?;
    let mut counts = Counts::default();
    let mut new = Vec::new();
    let end = rsync::run_program_lines(&hands.rsync, &args, |line| {
        if let Some(line) = line {
            read(line, &mut counts);
            if let (Some((What::New, _, name)), false) = (said(line), r.new) {
                new.push(name);
            }
        }
        counts.gone.len() > MOST || cancel.load(Ordering::Relaxed)
    });
    if counts.gone.len() > MOST {
        return Err(No::Never(crate::tr!(
            "지울 것이 {MOST}개가 넘어 하지 않음",
            "more than {MOST} would be deleted: not done"
        )));
    }
    match end {
        // (openrsync does not call them new when the folder is not there)
        RunOutcome::Done { .. } if r.new => Ok(Counts {
            new: counts.new + counts.changed,
            changed: 0,
            ..counts
        }),
        RunOutcome::Done { .. } => {
            let same = same(r, &counts.gone, hands, cancel)?;
            let other = |g: &Vec<u8>| !same.contains(g.strip_suffix(b"/").unwrap_or(g));
            counts.gone.retain(other);
            counts.replaced = replaced(&r.to, &new, hands, cancel)?;
            Ok(counts)
        }
        RunOutcome::Cancelled => Err(No::Never(cancelled_msg().into())),
        RunOutcome::Vanished { message, .. }
        | RunOutcome::Partial { message, .. }
        | RunOutcome::Failed { message, .. } => Err(No::There(message)),
    }
}

/// Count what `step` would do now; nothing is changed. Blocking.
pub fn count(step: &Sync, hands: &Hands, cancel: &AtomicBool) -> Result<Counts, No> {
    counted(&ready(step, hands, cancel)?, step.delete, hands, cancel)
}

/// Delete on the server what of `known` has to go now, by name: whatever else
/// has come there stays, and so does a folder with something else in it: those
/// are handed back.
fn delete(
    r: &Ready,
    known: &HashSet<&[u8]>,
    hands: &Hands,
    cancel: &AtomicBool,
    out: &Output,
) -> Result<Vec<Vec<u8>>, String> {
    // each prints what is gone; `+`: it is there again, `=`: not empty
    const FILE: Work = Work {
        all: "rm -f \"$@\" || r=1;",
        each: "if [ ! -e \"$n\" ] && [ ! -L \"$n\" ]; then printf '%s\\0' \"-$n\"; \
elif [ \"$r\" = 0 ]; then printf '%s\\0' \"+$n\"; fi;",
    };
    const FOLDER: Work = Work {
        all: "rmdir \"$@\" 2>/dev/null;",
        each: "if [ ! -e \"$n\" ] && [ ! -L \"$n\" ]; then k=-; \
elif [ ! -d \"$n\" ] || [ -n \"$(ls -A \"$n\")\" ]; then k==; \
elif rmdir \"$n\"; then k=-; else r=1; continue; fi; printf '%s\\0' \"$k$n\";",
    };
    // (the folder that was sent may have changed since the first count)
    let now = counted(r, true, hands, cancel).map_err(No::why)?;
    let tell = |sign: &str, name: &[u8], why: &str| {
        let name = String::from_utf8_lossy(name).replace(['\n', '\r'], "?");
        out.push(format!("{sign} {name}{why}").as_bytes());
    };
    let (gone, mut kept): (Vec<Vec<u8>>, Vec<Vec<u8>>) =
        (now.gone.into_iter()).partition(|g| known.contains(&g[..]));
    let (mut folders, files): (Vec<&[u8]>, Vec<&[u8]>) =
        (gone.iter().map(Vec::as_slice)).partition(|g| g.ends_with(b"/"));
    // (what is in a folder has the longer name)
    folders.sort_by_key(|f| std::cmp::Reverse(f.len()));
    let mut full = Vec::new();
    let (all, mut done) = (files.len() + folders.len(), 0);
    let files = files.chunks(AT_ONCE).map(|some| (some, &FILE));
    let folders = folders.chunks(AT_ONCE).map(|some| (some, &FOLDER));
    for (names, work) in files.chain(folders) {
        let (said, end) = done_there(&r.to, names, work, hands, cancel);
        for name in &said {
            match &name[..] {
                [b'-', b'.', b'/', name @ ..] => {
                    tell("-", name, "");
                    done += 1;
                }
                [b'=', b'.', b'/', name @ ..] => {
                    let why = t(" (비어 있지 않아 남김)", " (stays: not empty)");
                    tell("=", name, why);
                    full.push([name, b"/"].concat());
                }
                [b'+', b'.', b'/', name @ ..] => kept.push(name.to_vec()),
                _ => {}
            }
        }
        // (what the server did before the connection broke, say, is not known)
        end.map_err(|why| {
            crate::tr!(
                "{why} (지운 것으로 확인된 것: {done}/{all}개)",
                "{why} (known to be deleted: {done}/{all})"
            )
        })?;
    }
    for name in &kept {
        tell(
            "=",
            name,
            t(" (그 사이에 생겨 남김)", " (stays: it came since)"),
        );
    }
    // (a folder that one of those is in says nothing more)
    full.retain(|f| !kept.iter().any(|k| k.starts_with(f)));
    kept.append(&mut full);
    Ok(kept)
}

/// Do `step`. `known`: what the person agreed to have deleted; with anything
/// else to delete nothing is done, and [`Went::Deletes`] says what it is.
pub fn perform(
    step: &Sync,
    known: &[Vec<u8>],
    hands: &Hands,
    cancel: &AtomicBool,
    out: &Output,
) -> Went {
    let looked = ready(step, hands, cancel).and_then(|r| {
        let counts = counted(&r, step.delete, hands, cancel)?;
        Ok((r, counts))
    });
    let (r, counts) = match looked {
        Ok(looked) => looked,
        Err(no) => return Went::NotRun(no.why()),
    };
    let known: HashSet<&[u8]> = known.iter().map(Vec::as_slice).collect();
    if !counts.lost().all(|g| known.contains(&g[..])) {
        return Went::Deletes(counts);
    }
    if !hands.session.is_alive() {
        return Went::NotRun(SessionError::Disconnected.message());
    }
    let args = match argv(&r, hands, &How::Send) {
        Ok(args) => args,
        Err(no) => return Went::NotRun(no.why()),
    };
    let end = rsync::run_program_lines(&hands.rsync, &args, |line| {
        if let Some(line) = line {
            match said(line) {
                Some((what, _, name)) => {
                    let sign = match what {
                        What::New => "+",
                        What::Changed => "~",
                        What::Gone => "-",
                    };
                    let name = String::from_utf8_lossy(&name).replace(['\n', '\r'], "?");
                    out.push(format!("{sign} {name}").as_bytes());
                }
                None if line.starts_with(b"@@") => {}
                None => out.push(line),
            }
        }
        cancel.load(Ordering::Relaxed)
    });
    match end {
        RunOutcome::Done { .. } if counts.gone.is_empty() => Went::Done,
        RunOutcome::Done { .. } => match delete(&r, &known, hands, cancel, out) {
            Ok(left) if left.is_empty() => Went::Done,
            Ok(left) => Went::Left(left),
            Err(why) => Went::Failed(why),
        },
        RunOutcome::Cancelled => Went::Failed(cancelled_msg().into()),
        RunOutcome::Vanished { message, .. }
        | RunOutcome::Partial { message, .. }
        | RunOutcome::Failed { message, .. } => Went::Failed(message),
    }
}

#[cfg(test)]
#[path = "recipe_sync_tests.rs"]
mod tests;
