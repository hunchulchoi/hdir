//! A look at paths of a server (HDIR-585): what each one is, for the journal
//! and for an undo there. One script per batch prints one line for each path,
//! in their order, and never a name. A link is not followed. "Not there" is
//! only what the system says is not there; what cannot be read is an error.
//!
//! **Known limit:** times are whole seconds: busybox's `stat` has no more.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::journal_undo::Found;
use crate::platform::remote_bytes;
use crate::remote::{RemoteOs, sh_quote};
use crate::session::RemoteSession;

/// How long a look after an operation may take: the operation is done, and
/// its record goes without the values rather than wait.
pub const ONE_LIMIT: Duration = Duration::from_secs(10);
/// How long a look for a record or an undo may take.
pub const LOOK_LIMIT: Duration = Duration::from_secs(60);

/// What one path was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum At {
    Gone,
    /// `unlisted`: a folder whose emptiness was asked for and not told.
    There {
        found: Found,
        unlisted: bool,
    },
    Unread(String),
}

/// Has the server the `sh` and `stat` this needs? (Not one with SFTP alone,
/// and no Windows server.)
pub fn can_look(s: &RemoteSession) -> bool {
    !s.is_sftp() && !s.sftp_windows()
}

/// The options of `stat` for: mode with the type (hex), device, inode, size,
/// modified, changed, user, group.
pub fn stat_format(os: &RemoteOs) -> &'static str {
    match os {
        RemoteOs::Bsd => "stat -f '%Xp %d %i %z %m %c %u %g'",
        RemoteOs::Linux | RemoteOs::Other(_) => "stat -c '%f %d %i %s %Y %Z %u %g'",
    }
}

/// How `stat` says in the C locale that something is not there, for `case`.
/// (the tools written in Rust, as of Ubuntu 25.10, add the number)
pub const NOT_THERE: &str =
    "*'No such file or directory'|*'No such file or directory (os error 2)'";

/// The script for `paths`, each with whether to tell if a folder is empty.
pub fn script(os: &RemoteOs, paths: &[(&[u8], bool)]) -> Vec<u8> {
    // (`echo x` after the list: a name of newlines only is not lost, and a
    // list that failed does not say "x")
    let mut out = format!(
        "l() {{ s=$(LC_ALL=C {} -- \"$2\" 2>&1) || {{ case $s in \
         {NOT_THERE}) echo 'N .';; \
         *) printf 'E %s .\\n' \"$(printf '%s' \"${{s##*: }}\" | tr '\\n' ' ')\";; esac; return; }}; \
         x=-; if [ \"$1\" = e ] && [ -d \"$2\" ] && [ ! -L \"$2\" ]; then \
         if o=$(ls -A -- \"$2\" 2>/dev/null && echo x); then \
         if [ \"$o\" = x ]; then x=1; else x=0; fi; else x='?'; fi; fi; \
         printf 'F %s %s .\\n' \"$s\" \"$x\"; }}",
        stat_format(os)
    )
    .into_bytes();
    for (path, listed) in paths {
        let flag: &[u8] = if *listed { b"; l e " } else { b"; l - " };
        out.extend_from_slice(flag);
        out.extend_from_slice(&sh_quote(path));
    }
    out
}

/// The answer of [`script`] for `asked` paths.
pub fn parse(out: &[u8], asked: usize) -> Result<Vec<At>, String> {
    let odd = || {
        crate::i18n::t(
            "서버의 답을 읽을 수 없음",
            "The answer of the server cannot be read",
        )
        .to_string()
    };
    let text = String::from_utf8_lossy(out);
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != asked || (!text.is_empty() && !text.ends_with('\n')) {
        return Err(odd());
    }
    lines
        .into_iter()
        .map(|line| one_line(line).ok_or_else(odd))
        .collect()
}

/// What [`script`] said of its one path, when that is there.
pub fn found(out: &[u8]) -> Option<Found> {
    match parse(out, 1).ok()?.pop()? {
        At::There { found, .. } => Some(found),
        _ => None,
    }
}

fn one_line(line: &str) -> Option<At> {
    let body = line.strip_suffix(" .")?;
    if body == "N" {
        return Some(At::Gone);
    }
    if let Some(why) = body.strip_prefix("E ") {
        return Some(At::Unread(why.to_string()));
    }
    let f: Vec<&str> = body.strip_prefix("F ")?.split(' ').collect();
    let [kind, dev, ino, size, mtime, ctime, uid, gid, listed] = f[..] else {
        return None;
    };
    let kind = u32::from_str_radix(kind, 16).ok()?;
    let nanos = |secs: &str| secs.parse::<i64>().ok()?.checked_mul(1_000_000_000);
    let (dir, file, link) = match kind & 0o170000 {
        0o040000 => (true, false, false),
        0o100000 => (false, true, false),
        0o120000 => (false, false, true),
        _ => (false, false, false),
    };
    let len: u64 = size.parse().ok()?;
    let (empty, unlisted) = match listed {
        "1" => (true, false),
        "0" => (false, false),
        "-" => (file && len == 0, false),
        "?" => (false, true),
        _ => return None,
    };
    // (a device number is signed on some systems)
    let dev = dev.parse::<i128>().ok()? as u64;
    let found = Found {
        id: Some((dev, ino.parse().ok()?)),
        dir,
        file,
        len,
        mtime: Some(nanos(mtime)?),
        mode: kind & 0o7777,
        owner: (uid.parse().ok()?, gid.parse().ok()?),
        empty,
        link,
        ctime: Some(nanos(ctime)?),
    };
    Some(At::There { found, unlisted })
}

/// `dir/.`: a look follows a link to the folder there.
pub fn followed(dir: &Path) -> std::path::PathBuf {
    let mut through = dir.as_os_str().to_os_string();
    through.push("/.");
    through.into()
}

/// Look at `paths`, each with whether a folder's emptiness is asked for; as
/// many commands as they need, at most `limit` long together. A lost
/// connection does not mark the session dead. Blocking.
pub fn look(
    s: &RemoteSession,
    paths: &[(&Path, bool)],
    cancel: &AtomicBool,
    limit: Duration,
) -> Result<Vec<At>, String> {
    // each item: whether it is listed, then the path
    let items: Vec<Vec<u8>> = (paths.iter())
        .map(|(path, listed)| {
            let mut item = vec![u8::from(*listed)];
            item.extend_from_slice(&remote_bytes(path.as_os_str()));
            item
        })
        .collect();
    let refs: Vec<&[u8]> = items.iter().map(Vec::as_slice).collect();
    let build = |run: &[&[u8]]| {
        let run: Vec<_> = run.iter().map(|i| (&i[1..], i[0] != 0)).collect();
        script(&s.os, &run)
    };
    let mut all = Vec::with_capacity(paths.len());
    let until = std::time::Instant::now() + limit;
    for run in crate::remote::batches(&refs, build) {
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Err(crate::i18n::t(
                "서버가 제때 답하지 않음",
                "The server did not answer in time",
            )
            .to_string());
        }
        let out = s
            .exec_cancellable_within_quiet(&build(&run), left, cancel)
            .map_err(|e| e.message())?;
        if out.code != Some(0) {
            return Err(crate::session::first_line(
                &out.stderr,
                &crate::tr!("종료 코드 {}", "exit code {}", out.code.unwrap_or(-1)),
            ));
        }
        all.extend(parse(&out.stdout, run.len())?);
    }
    Ok(all)
}

/// What each of `paths` is, when all of them are there. Blocking.
pub fn all_there(s: &RemoteSession, paths: &[&Path], cancel: &AtomicBool) -> Option<Vec<Found>> {
    if !can_look(s) {
        return None;
    }
    let asked: Vec<_> = paths.iter().map(|&p| (p, false)).collect();
    let got = look(s, &asked, cancel, ONE_LIMIT).ok()?;
    got.into_iter()
        .map(|at| match at {
            At::There { found, .. } => Some(found),
            _ => None,
        })
        .collect()
}

#[cfg(test)]
#[path = "remote_look_tests.rs"]
mod tests;
