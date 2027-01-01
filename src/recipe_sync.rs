//! The `sync` step of a recipe (HDIR-572, docs/recipes.md §9): the content of
//! a folder made the same on the server by rsync. What it would do is counted
//! first, and nothing is deleted there that the person was not told of.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::i18n::t;
use crate::platform::remote_bytes;
use crate::recipe_exec::{Hands, Output, Went};
use crate::rsync::{self, BuildError, RemoteArgsMode, RunOutcome};
use crate::session::{SessionError, cancelled_msg};

/// More than this is not deleted in one go.
pub const MOST: usize = 20_000;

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

/// Prints what [`there`] reads.
fn there_cmd(to: &[u8]) -> Vec<u8> {
    let mut s = b"t=".to_vec();
    s.extend_from_slice(&crate::remote::sh_quote(to));
    s.extend_from_slice(
        b"; k=none; r=; \
if [ -d \"$t\" ]; then k=folder; r=$(CDPATH= cd \"$t\" 2>/dev/null && pwd -P) || k=closed; \
elif [ -e \"$t\" ] || [ -L \"$t\" ]; then k=other; \
elif [ -d \"$(dirname \"$t\")\" ]; then k=new; fi; \
h=$(cd 2>/dev/null && pwd -P); v=$(rsync --version 2>/dev/null | head -n 1); \
printf '%s\\0' \"$k\" \"$r\" \"$h\" \"$v\"",
    );
    s
}

fn there(out: &[u8]) -> Option<There> {
    let parts: Vec<&[u8]> = out.split(|b| *b == 0).collect();
    let [kind, real, home, rsync, b""] = parts[..] else {
        return None;
    };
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
        real: real.to_vec(),
        home: home.to_vec(),
        rsync: String::from_utf8_lossy(rsync).into_owned(),
    })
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

/// Whether there is a file anywhere in `dir`.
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
            if kind.is_file() {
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
    let it = there(&out.map_err(|e| No::There(e.message()))?.stdout).ok_or_else(|| {
        No::There(
            t(
                "서버의 답을 읽을 수 없음",
                "the server's answer cannot be read",
            )
            .into(),
        )
    })?;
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
    /// So many may be deleted.
    Do { most: usize },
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
    let delete = match how {
        How::Count { delete } => {
            args.push("-n".into());
            *delete
        }
        How::Do { most: 0 } => false,
        How::Do { most } => {
            // (what came there after the count is not to go with the rest)
            args.push(format!("--max-delete={most}").into());
            true
        }
    };
    if delete {
        args.push("--delete-after".into());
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
    let end = rsync::run_program_lines(&hands.rsync, &args, |line| {
        if let Some(line) = line {
            read(line, &mut counts);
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
        RunOutcome::Done { .. } => Ok(counts),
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

/// The exit code of rsync when there was more to delete than it may.
const TOO_MANY: i32 = 25;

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
    if !counts.gone.iter().all(|g| known.contains(&g[..])) {
        return Went::Deletes(counts);
    }
    if !hands.session.is_alive() {
        return Went::NotRun(SessionError::Disconnected.message());
    }
    let most = counts.gone.len();
    let args = match argv(&r, hands, &How::Do { most }) {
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
        RunOutcome::Done { .. } => Went::Done,
        RunOutcome::Cancelled => Went::Failed(cancelled_msg().into()),
        RunOutcome::Failed {
            code: Some(TOO_MANY),
            ..
        } => {
            let why = t(
                "서버에서 지울 것이 센 것보다 많아 멈춤 (그 사이에 생긴 것이 있음)",
                "stopped: there is more to delete on the server than was counted (something new came there)",
            );
            Went::Failed(why.into())
        }
        RunOutcome::Vanished { message, .. }
        | RunOutcome::Partial { message, .. }
        | RunOutcome::Failed { message, .. } => Went::Failed(message),
    }
}

#[cfg(test)]
#[path = "recipe_sync_tests.rs"]
mod tests;
