//! Undo of a record of a server (HDIR-585): a rename, a new folder, a new
//! empty file and a change of permissions or of the owner. It needs the
//! connection of a panel on that server; none is opened for it.
//!
//! The rules are those of [`super`]: [`disk`] looks once at all that
//! [`super::plan`] asks about, and [`run`] looks again before it acts. Each
//! item is then checked and acted on in one script ([`act_cmd`]), so that no
//! round trip lies between the two. Nothing is removed but an empty folder
//! (`rmdir`) and an empty file that the operation made.
//!
//! **Known limits:** times are whole seconds, so a setuid or setgid bit is
//! never given back. A script checks and acts by path: what another program
//! does between its two commands is not seen. Links above an item are not
//! looked at, unlike here: many servers have them (`current`), a rename stays
//! in its folder, and the item is known by its device and inode. A server is
//! known by its name in hdir: where that leads to another machine by now, only
//! the device, the inode and the time (of a change of permissions or the
//! owner, the value) tell its items apart.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::{Bin, Disk, Found, Ran, Row, Why, changed, plan, server_host};
use crate::i18n::t;
use crate::journal::{Entry, Item, Op};
use crate::platform::remote_bytes;
use crate::remote::{NOT_EMPTY, RENAME_EXISTS, RemoteOs, rename_cmd, rm_empty_cmd, sh_quote};
use crate::remote_look::{self, At};
use crate::session::{RemoteSession, first_line};
use crate::trash::Watch;

/// Exit codes of [`act_cmd`], beside [`RENAME_EXISTS`] and [`NOT_EMPTY`].
pub const GONE: i32 = 80;
/// Another item has the name.
pub const OTHER: i32 = 81;
/// Its permissions or owner are not those the operation left.
pub const CHANGED: i32 = 82;
/// It could not be looked at (said on stderr).
pub const UNREAD: i32 = 83;

/// Can the connection `s` undo a record of the server `host`?
pub fn usable(s: &RemoteSession, host: &str) -> bool {
    s.name == host && s.is_alive() && remote_look::can_look(s)
}

/// Why nothing is done without such a connection.
pub fn needs_panel(host: &str) -> String {
    let host = crate::compare_view::sanitize(host);
    crate::tr!(
        "{host}에 접속한 패널이 있어야 되돌릴 수 있음",
        "Undoing needs a panel connected to {host}"
    )
}

/// The paths a plan of `entry` asks about, each with whether its emptiness
/// is asked for: every item with an identity, and its old place.
pub fn wanted(entry: &Entry) -> Vec<(PathBuf, bool)> {
    let mut out = BTreeMap::new();
    for item in entry.items.iter().filter(|i| i.did()) {
        if item.dev.is_none() || item.ino.is_none() {
            continue;
        }
        let Some(now) = entry.current(item) else {
            continue;
        };
        for path in [&now, &entry.original(item)] {
            out.entry(path.clone()).or_insert(false);
        }
        if entry.op == Op::Mkdir {
            out.insert(now, true);
        }
    }
    out.into_iter().collect()
}

/// What one look said of the paths of a record.
#[derive(Debug, Default)]
pub struct ServerDisk(HashMap<PathBuf, At>);

impl Disk for ServerDisk {
    fn look(&self, path: &Path) -> io::Result<Option<Found>> {
        match self.0.get(path) {
            Some(At::Gone) => Ok(None),
            Some(At::There { found, .. }) => Ok(Some(found.clone())),
            Some(At::Unread(why)) => Err(io::Error::other(why.clone())),
            None => Err(io::Error::other(t("살펴보지 않음", "not looked at"))),
        }
    }

    fn empty(&self, path: &Path, found: &Found) -> io::Result<bool> {
        match self.0.get(path) {
            Some(At::There { unlisted: true, .. }) => Err(io::Error::other(t(
                "폴더를 읽을 수 없음",
                "the folder cannot be read",
            ))),
            _ => Ok(found.empty),
        }
    }
}

/// Look at all a plan of `entry` asks about, in one go. Blocking.
pub fn disk(entry: &Entry, s: &RemoteSession, cancel: &AtomicBool) -> Result<ServerDisk, String> {
    let wanted = wanted(entry);
    let asked: Vec<(&Path, bool)> = wanted.iter().map(|(p, l)| (p.as_path(), *l)).collect();
    let got = remote_look::look(s, &asked, cancel, remote_look::LOOK_LIMIT)?;
    Ok(ServerDisk(
        wanted.into_iter().map(|(p, _)| p).zip(got).collect(),
    ))
}

/// The script that undoes `item`, which is at `now` and was at `was`: it
/// checks and then acts. `None`: nothing may be done with what the record
/// has.
pub fn act_cmd(os: &RemoteOs, op: Op, item: &Item, now: &Path, was: &Path) -> Option<Vec<u8>> {
    let (dev, ino) = item.dev.zip(item.ino)?;
    let id = format!("{dev}:{ino}");
    let path = remote_bytes(now.as_os_str());
    let old = remote_bytes(was.as_os_str());
    let stat = remote_look::stat_format(os);
    // `$1`..`$8` of the item, in the order of `stat_format`
    let look = |p: &[u8]| {
        let mut o = format!("s=$(LC_ALL=C {stat} -- ").into_bytes();
        o.extend(sh_quote(p));
        o.extend_from_slice(
            format!(
                " 2>&1) || {{ case $s in {}) exit {GONE};; esac; \
                 printf '%s\\n' \"$s\" >&2; exit {UNREAD}; }}; set -- $s; ",
                remote_look::NOT_THERE
            )
            .as_bytes(),
        );
        o
    };
    let mut cmd = Vec::new();
    cmd.extend(look(&path));
    cmd.extend_from_slice(format!("[ \"$2:$3\" = '{id}' ] || exit {OTHER}; ").as_bytes());
    // the type bits of `$1`
    let kind = |want: u32| format!("[ $((0x$1 & 0170000)) = {want} ] || exit {OTHER}; ");
    let no_link = format!("[ $((0x$1 & 0170000)) = 40960 ] && exit {CHANGED}; ");
    let quoted = sh_quote(&path);
    match op {
        Op::Rename => {
            cmd.extend(rename_cmd(&path, &old));
            cmd.extend_from_slice(b" || exit $?; ");
            // (`mv -n` may leave it and say nothing)
            cmd.extend(look(&old));
            cmd.extend_from_slice(
                format!("[ \"$2:$3\" = '{id}' ] || exit {RENAME_EXISTS}").as_bytes(),
            );
        }
        Op::Mkdir => {
            cmd.extend_from_slice(kind(0o040000).as_bytes());
            cmd.extend_from_slice(b"e=$(LC_ALL=C rmdir -- ");
            cmd.extend(quoted);
            cmd.extend_from_slice(
                format!(
                    " 2>&1) || {{ case $e in *'Directory not empty') exit {NOT_EMPTY};; esac; \
                     printf '%s\\n' \"$e\" >&2; exit 1; }}"
                )
                .as_bytes(),
            );
        }
        Op::NewFile => {
            cmd.extend_from_slice(kind(0o100000).as_bytes());
            cmd.extend(rm_empty_cmd(&path));
        }
        Op::Chmod => {
            let (was, left) = item.mode_was.zip(item.mode_now)?;
            // (times of whole seconds cannot say that nothing changed)
            if was & 0o6000 != 0 {
                return None;
            }
            cmd.extend_from_slice(no_link.as_bytes());
            cmd.extend_from_slice(
                format!("[ $((0x$1 & 07777)) = {left} ] || exit {CHANGED}; ").as_bytes(),
            );
            // (five digits: also takes a folder's set-id bits away)
            cmd.extend_from_slice(format!("chmod -- {was:05o} ").as_bytes());
            cmd.extend(quoted);
        }
        Op::Chown => {
            let (was, left) = item.owner_was.zip(item.owner_now)?;
            cmd.extend_from_slice(no_link.as_bytes());
            cmd.extend_from_slice(
                format!(
                    "[ \"$7:$8\" = '{}:{}' ] || exit {CHANGED}; ",
                    left.0, left.1
                )
                .as_bytes(),
            );
            cmd.extend_from_slice(format!("chown -h -- {}:{} ", was.0, was.1).as_bytes());
            cmd.extend(quoted);
        }
        _ => return None,
    }
    Some(cmd)
}

/// Why the script of `op` did not undo.
fn refused(code: Option<i32>, stderr: &[u8]) -> String {
    let said = || {
        let code = code.unwrap_or(-1);
        first_line(stderr, &crate::tr!("종료 코드 {}", "exit code {}", code))
    };
    let why = match code {
        Some(GONE) => Why::Gone,
        Some(OTHER) => Why::OtherFile,
        Some(CHANGED) => Why::Changed,
        Some(RENAME_EXISTS) => Why::Taken,
        Some(NOT_EMPTY) => Why::NotEmpty,
        Some(UNREAD) => Why::Unreadable(said()),
        _ => return said(),
    };
    changed(&why)
}

/// Undo the items `go` of `entry`, the ones the preview showed, over `s`.
/// A cancel of `watch` stops it between two items. Blocking.
pub fn run(entry: &Entry, go: &HashSet<usize>, s: &RemoteSession, watch: &Watch) -> Ran {
    let mut ran = Ran {
        host: server_host(entry).map(str::to_string),
        ..Ran::default()
    };
    if watch.cancelled() {
        ran.cancelled = go.len();
        return ran;
    }
    let disk = match disk(entry, s, &watch.cancel) {
        Ok(disk) => disk,
        Err(_) if watch.cancelled() => {
            ran.cancelled = go.len();
            return ran;
        }
        Err(e) => {
            ran.errors.push(e);
            return ran;
        }
    };
    let found = plan(entry, &[], &disk, &Bin::NoView, Some(go));
    let mut rows: Vec<&Row> = Vec::new();
    for row in found.rows.iter().filter(|r| go.contains(&r.index)) {
        match &row.skip {
            None => rows.push(row),
            Some(why) => ran.skip(row, changed(why)),
        }
    }
    // (what was changed last first: a folder that is closed again would keep
    // from what is in it)
    if matches!(entry.op, Op::Chmod | Op::Chown) {
        rows.reverse();
    }
    let mut lost = false;
    for (n, row) in rows.iter().enumerate() {
        if watch.cancelled() {
            ran.cancelled += rows.len() - n;
            break;
        }
        if !s.is_alive() {
            let why = crate::session::disconnected_msg();
            ran.skip(row, crate::tr!("{why}: 하지 않음", "{why}: not done"));
            continue;
        }
        if lost {
            ran.skip(
                row,
                t(
                    "앞의 결과를 알 수 없어 하지 않음",
                    "not done: how the one before ended is not known",
                )
                .into(),
            );
            continue;
        }
        let item = &entry.items[row.index];
        let Some(cmd) = act_cmd(&s.os, entry.op, item, &row.now, &row.was) else {
            ran.skip(row, Why::NoIdentity.text());
            continue;
        };
        match s.exec(&cmd) {
            Ok(out) if out.code == Some(0) => {
                ran.done.push(row.was.clone());
                if !matches!(entry.op, Op::Chmod | Op::Chown) {
                    ran.gone.push(row.now.clone());
                }
            }
            Ok(out) => ran.skip(row, refused(out.code, &out.stderr)),
            // (it was sent: the server may have done it)
            Err(e) => {
                lost = true;
                ran.unknown += 1;
                let why = e.message();
                ran.skip(
                    row,
                    crate::tr!(
                        "{why}: 되돌렸는지 알 수 없음",
                        "{why}: whether it was undone is not known"
                    ),
                );
            }
        }
    }
    ran
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
