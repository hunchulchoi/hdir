//! File operations on a remote host over a [`RemoteSession`]: mkdir, rename,
//! delete, preview reads, and transfers for editing. Everything here blocks;
//! callers run it on a worker thread. Command construction lives in
//! [`crate::remote`]; these functions add validation and result mapping.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::journal_undo::Found;
use crate::platform::{os_bytes, os_from_bytes, remote_bytes};
use crate::preview::{self, Limits, Preview};
use crate::remote::{
    DELETE_NO_CWD, DELETE_NO_HOME, DELETE_PROTECTED, NOT_EMPTY, PREVIEW_BROKEN, PREVIEW_DIR,
    PREVIEW_MISSING, PREVIEW_SPECIAL, REMOTE_DIR_CAP, RENAME_EXISTS, REPLACE_BACKUP_KEPT,
    REPLACE_CHANGED, REPLACE_GROUP, REPLACE_NOT_OWNER, REPLACE_RESTORED, REPLACE_SIZE, UNSAFE_DIR,
    chmod_cmd, chown_cmd, delete_check_cmd, delete_cmd, mkdir_cmd, mktemp_cmd, new_file_cmd,
    preview_cmd, rename_cmd, replace_cmd, resolve_cmd, rm_empty_cmd, rm_file_cmd, rmdir_cmd,
    stamp_cmd, symlink_cmd, toggle_exec_cmd,
};
use crate::remote::{Endpoint, scp_argv};
use crate::session::{
    CmdOutput, RemoteSession, TRANSFER_TIMEOUT, cancelled_msg, cd_cmd, disconnected_msg,
    first_line, goto_cmd,
};
use crate::sftp_ops::End;

/// Resolve `target` (as typed after `cd`) against `cwd` on the host.
pub fn resolve_cd(s: &RemoteSession, cwd: &Path, target: &str) -> Result<PathBuf, String> {
    if s.is_sftp() {
        let at = crate::sftp_panel::resolve(s, cwd, target, false)?;
        return match at.focus {
            None => Ok(at.dir),
            Some(_) => Err(crate::tr!("폴더가 아님", "Not a folder")),
        };
    }
    let out = run_ok(s, &cd_cmd(&remote_bytes(cwd.as_os_str()), target))?;
    let end = out.stdout.iter().position(|&b| b == 0).unwrap_or(0);
    if end == 0 || out.stdout[0] != b'/' {
        return Err(crate::tr!(
            "원격 경로를 알 수 없음",
            "Cannot determine the remote path"
        ));
    }
    Ok(PathBuf::from(os_from_bytes(out.stdout[..end].to_vec())))
}

/// Where a typed path ends up on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goto {
    pub dir: PathBuf,
    /// The entry the cursor goes to: the typed path named a file.
    pub focus: Option<OsString>,
    /// The typed name is not there (`dir` is the folder it would be in).
    pub missing: bool,
}

/// [`resolve_cd`], and when `target` is no folder, its folder and name
/// instead (a name that is not there too, when `missing_ok`).
pub fn resolve_goto(
    s: &RemoteSession,
    cwd: &Path,
    target: &str,
    missing_ok: bool,
) -> Result<Goto, String> {
    if s.is_sftp() {
        return crate::sftp_panel::resolve(s, cwd, target, missing_ok);
    }
    let err = match resolve_cd(s, cwd, target) {
        Ok(dir) => {
            return Ok(Goto {
                dir,
                focus: None,
                missing: false,
            });
        }
        Err(e) => e,
    };
    if !s.is_alive() || err == crate::session::disconnected_msg() {
        return Err(err);
    }
    // not a folder: its folder and the name in it, or the folder's own error
    let Ok(out) = s.exec(&goto_cmd(&remote_bytes(cwd.as_os_str()), target)) else {
        return Err(err);
    };
    if out.code != Some(0) {
        return Err(err);
    }
    let mut fields = out.stdout.split(|&b| b == 0);
    let (Some(kind), Some(dir), Some(name)) = (fields.next(), fields.next(), fields.next()) else {
        return Err(err);
    };
    let missing = kind == b"m";
    if (kind != b"f" && !missing) || dir.first() != Some(&b'/') || name.is_empty() {
        return Err(err);
    }
    if missing && !missing_ok {
        return Err(err);
    }
    Ok(Goto {
        dir: PathBuf::from(os_from_bytes(dir.to_vec())),
        focus: Some(os_from_bytes(name.to_vec())),
        missing,
    })
}

/// [`resolve_goto`] for each of `forms` (see [`crate::goto::candidates`]) in
/// turn: the first that names something wins; else the last name that is
/// missing from a folder that is there (when `missing_ok`); else the last
/// error.
pub fn resolve_goto_any(
    s: &RemoteSession,
    cwd: &Path,
    forms: &[String],
    missing_ok: bool,
) -> Result<Goto, String> {
    let mut missing = None;
    let mut error = crate::tr!("경로가 비어 있음", "The path is empty");
    for form in forms {
        match resolve_goto(s, cwd, form, missing_ok) {
            Ok(g) if g.missing => missing = Some(g),
            Ok(g) => return Ok(g),
            Err(e) if !s.is_alive() || e == crate::session::disconnected_msg() => return Err(e),
            Err(e) => error = e,
        }
    }
    missing.ok_or(error)
}

/// Text shown for a FIFO, socket or device (same as the local Enter message).
pub fn special_file() -> &'static str {
    crate::i18n::t("특수 파일은 열 수 없음", "Cannot open a special file")
}

/// A name that is safe to join onto a remote directory.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\0') {
        return Err(crate::tr!("잘못된 이름", "Invalid name"));
    }
    // joined on Windows, these would leave the current remote folder
    if !crate::platform::plain_remote_name(std::ffi::OsStr::new(name)) {
        return Err(crate::tr!("잘못된 이름", "Invalid name"));
    }
    Ok(())
}

/// `build` over `paths`, in as many commands as one `ssh` call can carry
/// ([`crate::remote::batches`]); every run is tried (the commands go on
/// past a failing path), the first error is the answer.
///
/// A whole tree may take long, so there is no
/// [`CMD_TIMEOUT`](crate::session::CMD_TIMEOUT). `cancel` ends the command
/// that runs (the server may still finish it) and sends no more; the answer
/// is then [`cancelled_msg`](crate::session::cancelled_msg), unless
/// something had failed before.
fn run_runs(
    s: &RemoteSession,
    paths: &[&[u8]],
    cancel: &AtomicBool,
    build: impl Fn(&[&[u8]]) -> Vec<u8>,
) -> Result<(), String> {
    // every line the server said, one per item it could not change
    let mut said: Vec<String> = Vec::new();
    let joined = |said: Vec<String>| match said.is_empty() {
        true => Ok(()),
        false => Err(said.join("\n")),
    };
    for run in crate::remote::batches(paths, &build) {
        if cancel.load(Ordering::Relaxed) {
            return joined(said).and_then(|()| Err(crate::session::cancelled_msg().into()));
        }
        match s.exec_cancellable(&build(&run), cancel) {
            Err(e) => said.push(e.message()),
            Ok(out) if out.code == Some(0) => {}
            Ok(out) => {
                let text = String::from_utf8_lossy(&out.stderr);
                let before = said.len();
                said.extend(
                    text.lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(str::to_string),
                );
                if said.len() == before
                    && let Err(e) = ok_or_stderr(out)
                {
                    said.push(e);
                }
            }
        }
        said.truncate(crate::fail_box::MAX_ITEMS);
    }
    joined(said)
}

/// Run `cmd`; a non-zero exit becomes the first stderr line.
fn run_ok(s: &RemoteSession, cmd: &[u8]) -> Result<CmdOutput, String> {
    ok_or_stderr(s.exec(cmd).map_err(|e| e.message())?)
}

fn ok_or_stderr(out: CmdOutput) -> Result<CmdOutput, String> {
    if out.code == Some(0) {
        return Ok(out);
    }
    Err(first_line(
        &out.stderr,
        &crate::tr!("종료 코드 {}", "exit code {}", out.code.unwrap_or(-1)),
    ))
}

/// The path an operation made, and what is there, where that was asked for
/// and could be told.
pub type Made = Result<(PathBuf, Option<Found>), String>;

/// Run `cmd`, which makes `path`, and with `look` tell in the same command
/// what is there then: no other item can take the name in between, and the
/// connection cannot go.
fn exec_making(
    s: &RemoteSession,
    cmd: Vec<u8>,
    path: &Path,
    look: bool,
) -> Result<(CmdOutput, Option<Found>), String> {
    let path = remote_bytes(path.as_os_str());
    let cmd = match look {
        true => crate::remote::cat(&[
            &cmd,
            b" || exit $?; ",
            &crate::remote_look::script(&s.os, &[(&path, false)]),
        ]),
        false => cmd,
    };
    let out = s.exec(&cmd).map_err(|e| e.message())?;
    let seen = look.then(|| crate::remote_look::found(&out.stdout));
    Ok((out, seen.flatten()))
}

/// `mkdir -- parent/name` (never `-p`: an existing name is an error).
pub fn mkdir(s: &RemoteSession, parent: &Path, name: &str) -> Result<PathBuf, String> {
    mkdir_seen(s, parent, name, false).map(|made| made.0)
}

/// [`mkdir`] that tells, with `look`, what is there then.
pub fn mkdir_seen(s: &RemoteSession, parent: &Path, name: &str, look: bool) -> Made {
    if s.is_sftp() {
        return crate::sftp_ops::mkdir(s, parent, name).map(|path| (path, None));
    }
    validate_name(name)?;
    let path = parent.join(name);
    let cmd = mkdir_cmd(&remote_bytes(path.as_os_str()));
    let (out, seen) = exec_making(s, cmd, &path, look)?;
    ok_or_stderr(out)?;
    Ok((path, seen))
}

/// An empty file `parent/name`; an existing name is an error.
pub fn new_file(s: &RemoteSession, parent: &Path, name: &str) -> Result<PathBuf, String> {
    new_file_seen(s, parent, name, false).map(|made| made.0)
}

/// [`new_file`] that tells, with `look`, what is there then.
pub fn new_file_seen(s: &RemoteSession, parent: &Path, name: &str, look: bool) -> Made {
    if s.is_sftp() {
        return crate::sftp_ops::new_file(s, parent, name).map(|path| (path, None));
    }
    validate_name(name)?;
    let path = parent.join(name);
    let cmd = new_file_cmd(&remote_bytes(path.as_os_str()));
    let (out, seen) = exec_making(s, cmd, &path, look)?;
    match out.code {
        Some(0) => Ok((path, seen)),
        Some(RENAME_EXISTS) => Err(crate::tr!("이미 존재함: {name}", "Already exists: {name}")),
        c => Err(first_line(
            &out.stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
        )),
    }
}

/// Remove a file made by [`new_file`], only while it is still empty.
pub fn rm_empty(s: &RemoteSession, path: &Path) -> Result<(), String> {
    if s.is_sftp() {
        return crate::sftp_ops::rm_empty(s, path);
    }
    let out = s
        .exec(&rm_empty_cmd(&remote_bytes(path.as_os_str())))
        .map_err(|e| e.message())?;
    match out.code {
        Some(0) => Ok(()),
        Some(NOT_EMPTY) => Err(not_empty_msg()),
        c => Err(first_line(
            &out.stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
        )),
    }
}

/// The created file was written to, replaced or removed since.
pub fn not_empty_msg() -> String {
    crate::i18n::t(
        "비어 있지 않거나 이미 없는 파일이라 지우지 않음",
        "not removed: the file is no longer empty, or gone",
    )
    .into()
}

/// Rename `from` to `new_name` in the same directory without replacing.
pub fn rename(s: &RemoteSession, from: &Path, new_name: &str) -> Result<PathBuf, String> {
    rename_seen(s, from, new_name, false).map(|made| made.0)
}

/// [`rename`] that tells, with `look`, what is there then.
pub fn rename_seen(s: &RemoteSession, from: &Path, new_name: &str, look: bool) -> Made {
    if s.is_sftp() {
        return crate::sftp_ops::rename(s, from, new_name).map(|path| (path, None));
    }
    validate_name(new_name)?;
    let to = from.with_file_name(new_name);
    let cmd = rename_cmd(
        &remote_bytes(from.as_os_str()),
        &remote_bytes(to.as_os_str()),
    );
    let (out, seen) = exec_making(s, cmd, &to, look)?;
    match out.code {
        Some(0) => Ok((to, seen)),
        Some(RENAME_EXISTS) => Err(crate::tr!(
            "이미 존재함: {new_name}",
            "Already exists: {new_name}"
        )),
        c => Err(first_line(
            &out.stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
        )),
    }
}

/// `rmdir` (only an empty directory goes away).
pub fn rmdir(s: &RemoteSession, path: &Path) -> Result<(), String> {
    if s.is_sftp() {
        return crate::sftp_ops::rmdir(s, path);
    }
    run_ok(s, &rmdir_cmd(&remote_bytes(path.as_os_str()))).map(|_| ())
}

/// `chmod [-R] <mode> -- <paths...>` on a remote Unix host.
pub fn chmod(
    s: &RemoteSession,
    mode: u32,
    recursive: bool,
    paths: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let raw: Vec<Vec<u8>> = paths
        .iter()
        .map(|p| remote_bytes(p.as_os_str()).into_owned())
        .collect();
    let refs: Vec<&[u8]> = raw.iter().map(Vec::as_slice).collect();
    run_runs(s, &refs, cancel, |r| chmod_cmd(mode, recursive, r))
}

/// Toggle execute bits on remote non-symlink entries.
pub fn toggle_exec(
    s: &RemoteSession,
    paths: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let raw: Vec<Vec<u8>> = paths
        .iter()
        .map(|p| remote_bytes(p.as_os_str()).into_owned())
        .collect();
    let refs: Vec<&[u8]> = raw.iter().map(Vec::as_slice).collect();
    run_runs(s, &refs, cancel, toggle_exec_cmd)
}

/// `chown [-R] -h -- <spec> <paths...>` on a remote Unix host.
pub fn chown(
    s: &RemoteSession,
    spec: &str,
    recursive: bool,
    paths: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let raw: Vec<Vec<u8>> = paths
        .iter()
        .map(|p| remote_bytes(p.as_os_str()).into_owned())
        .collect();
    let refs: Vec<&[u8]> = raw.iter().map(Vec::as_slice).collect();
    run_runs(s, &refs, cancel, |r| chown_cmd(spec, recursive, r))
}

/// `ln -s -- <target> <link_path>` on a remote Unix host; `cancel` stops
/// waiting for it (the server may still make it).
pub fn symlink(
    s: &RemoteSession,
    target: &Path,
    link_path: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let cmd = symlink_cmd(
        &remote_bytes(target.as_os_str()),
        &remote_bytes(link_path.as_os_str()),
    );
    let out = s.exec_cancellable(&cmd, cancel).map_err(|e| e.message())?;
    ok_or_stderr(out).map(|_| ())
}

/// `cwd` as bytes and `names` as bytes, refusing anything that is not a
/// plain child name (empty, `.`, `..`, containing `/`) or a relative `cwd`.
pub(crate) fn delete_args(
    cwd: &Path,
    names: &[OsString],
) -> Result<(Vec<u8>, Vec<Vec<u8>>), String> {
    let base = remote_bytes(cwd.as_os_str()).into_owned();
    if base.first() != Some(&b'/') {
        return Err(crate::tr!(
            "삭제 거부: 절대 경로가 아님",
            "Delete refused: not an absolute path"
        ));
    }
    if names.is_empty() {
        return Err(crate::tr!("삭제할 항목 없음", "Nothing to delete"));
    }
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        let n = os_bytes(n).into_owned();
        if n.is_empty() || n == b"." || n == b".." || n.contains(&b'/') || n.contains(&0) {
            return Err(crate::tr!(
                "삭제 거부: 잘못된 이름 {:?}",
                "Delete refused: invalid name {:?}",
                String::from_utf8_lossy(&n)
            ));
        }
        out.push(n);
    }
    Ok((base, out))
}

/// Permanently delete `names` in `cwd` with `rm -rf`. One remote script
/// resolves the home, `cwd` and every target physically and refuses (before
/// any `rm`) to touch `/`, the remote home or an ancestor of it, even when
/// reached through symlinks (see [`delete_cmd`]).
///
/// Many names go in as many scripts as one `ssh` call can carry, each with
/// the same checks; the first that fails stops the rest.
pub fn delete(s: &RemoteSession, cwd: &Path, names: &[OsString]) -> Result<(), String> {
    delete_telling(s, cwd, names, &AtomicBool::new(false), &Default::default())
}

/// [`delete`], telling in `ends` what became of the names, in order, as far as
/// it is known; one that is not told of was not touched. `cancel` stops it.
pub fn delete_telling(
    s: &RemoteSession,
    cwd: &Path,
    names: &[OsString],
    cancel: &AtomicBool,
    ends: &std::sync::Mutex<Vec<End>>,
) -> Result<(), String> {
    if s.is_sftp() {
        return crate::sftp_ops::delete_telling(s, cwd, names, cancel, ends);
    }
    let tell = |end: End, n: usize| {
        if let Ok(mut ends) = ends.lock() {
            ends.extend(std::iter::repeat_n(end, n));
        }
    };
    let (base, names) = delete_args(cwd, names)?;
    let refs: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
    let runs = crate::remote::batches(&refs, |r| delete_cmd(&base, r));
    if runs.len() > 1 {
        // every name checked before any is removed (each run checks again)
        for run in crate::remote::batches(&refs, |r| delete_check_cmd(&base, r)) {
            let out = s.exec(&delete_check_cmd(&base, &run));
            deleted(&out.map_err(|e| e.message())?).map_err(|e| e.why)?;
        }
    }
    let mut gone = 0;
    for run in &runs {
        if let Err(NotDeleted { why: e, began }) = delete_run(s, &delete_cmd(&base, run), cancel) {
            // (`rm -rf` does not say what went before it failed)
            if began {
                tell(End::Partly, run.len());
            }
            if cancel.load(Ordering::SeqCst) {
                let told = crate::tr!(
                    "삭제를 취소함: {}개 중 {}개 지움",
                    "Delete cancelled: {1} of {0} deleted",
                    refs.len(),
                    gone
                );
                return Err(match began {
                    false => told,
                    true => crate::tr!(
                        "{told} · 지우던 {}개는 일부나 전부가 지워졌을 수 있음",
                        "{told} · {} being deleted may be partly or wholly gone",
                        run.len()
                    ),
                });
            }
            return Err(match gone {
                0 => e,
                _ => crate::tr!(
                    "{}개 중 적어도 {}개 지운 뒤 멈춤: {}",
                    "Stopped after deleting at least {1} of {0}: {2}",
                    refs.len(),
                    gone,
                    e
                ),
            });
        }
        gone += run.len();
        tell(End::Gone, run.len());
    }
    Ok(())
}

/// Why a [`delete_run`] failed, and whether it may have removed something.
struct NotDeleted {
    why: String,
    began: bool,
}

/// Run a [`delete_cmd`]: a big folder takes minutes, so it has the time of a
/// transfer, and `cancel` stops it on the server too.
fn delete_run(s: &RemoteSession, cmd: &[u8], cancel: &AtomicBool) -> Result<(), NotDeleted> {
    const SAID_MAX: usize = 64 * 1024;
    let not_begun = |why: &str| NotDeleted {
        why: why.to_string(),
        began: false,
    };
    if cancel.load(Ordering::SeqCst) {
        return Err(not_begun(cancelled_msg()));
    }
    let stream = s.follow_stream(cmd).map_err(|e| not_begun(&e.message()))?;
    let out = crate::monitor_remote::collect(stream, cancel, TRANSFER_TIMEOUT, SAID_MAX, 0)
        .map_err(|why| NotDeleted { why, began: true })?;
    // (255 is ssh's own: `rm` ends with 0 or 1)
    if out.code == Some(255) {
        s.set_alive(false);
        return Err(NotDeleted {
            why: disconnected_msg().to_string(),
            began: true,
        });
    }
    deleted(&out)
}

/// What the end of a [`delete_cmd`] or a [`delete_check_cmd`] says.
fn deleted(out: &CmdOutput) -> Result<(), NotDeleted> {
    let refused = |why: String| NotDeleted { why, began: false };
    match out.code {
        Some(0) => Ok(()),
        Some(DELETE_PROTECTED) => Err(refused(crate::tr!(
            "삭제 거부: 원격 홈 디렉터리(또는 상위)는 지울 수 없음",
            "Delete refused: the remote home directory (or above) cannot be deleted"
        ))),
        Some(DELETE_NO_HOME) => Err(refused(crate::tr!(
            "삭제 거부: 원격 홈 디렉터리를 알 수 없음",
            "Delete refused: remote home directory unknown"
        ))),
        Some(DELETE_NO_CWD) => Err(refused(crate::tr!(
            "삭제 거부: 원격 현재 경로를 확인할 수 없음",
            "Delete refused: cannot check the remote current path"
        ))),
        c => Err(NotDeleted {
            why: first_line(
                &out.stderr,
                &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
            ),
            began: true,
        }),
    }
}

/// Whether a remote path (or its symlink target on the server) names a secret
/// `.env` file. Call only on worker threads when `mask_env` is enabled.
///
/// When `known_symlink` is `true` (the panel listing already reported
/// `EntryKind::Symlink`), an unresolved or failed symlink lookup fails closed
/// (`true`).
pub fn is_secret_env_remote(s: &RemoteSession, path: &Path, known_symlink: bool) -> bool {
    if crate::env_guard::is_secret_env_path(path) {
        return true;
    }
    if !known_symlink {
        return false;
    }
    if s.is_sftp() {
        return crate::sftp_panel::leads_to_secret(s, path);
    }
    let bytes = remote_bytes(path.as_os_str());
    match s.exec(&crate::remote::resolve_link_cmd(&bytes)) {
        Ok(out) if out.code == Some(0) => {
            let target = String::from_utf8_lossy(&out.stdout);
            let target = target.trim_end_matches(['\r', '\n']);
            if target.is_empty() {
                // Known symlink but target could not be determined -> fail closed.
                true
            } else {
                crate::env_guard::is_secret_env_path(Path::new(target))
            }
        }
        // Unresolved symlink (`LINK_UNRESOLVED`) or failed lookup on a known symlink -> fail closed.
        _ => true,
    }
}

/// Like [`is_secret_env_remote`] when the caller does not know whether `path`
/// is a symlink (for example, any remote F3/Enter/Open-with/search-hit viewer).
/// Any non-zero exit or SSH error fails closed (`true`).
pub fn is_secret_env_remote_probe(s: &RemoteSession, path: &Path) -> bool {
    if crate::env_guard::is_secret_env_path(path) {
        return true;
    }
    if s.is_sftp() {
        return crate::sftp_panel::leads_to_secret(s, path);
    }
    let bytes = remote_bytes(path.as_os_str());
    match s.exec(&crate::remote::resolve_link_cmd(&bytes)) {
        Ok(out) if out.code == Some(0) => {
            let target = String::from_utf8_lossy(&out.stdout);
            let target = target.trim_end_matches(['\r', '\n']);
            !target.is_empty() && crate::env_guard::is_secret_env_path(Path::new(target))
        }
        // Any non-zero exit (including `LINK_UNRESOLVED` or command/SSH failure) fails closed.
        _ => true,
    }
}

/// Read the head of a remote file (or summarize a directory) like the local
/// preview does: at most `limits.max_bytes` (+3 so a split character can be
/// completed) cross the wire, then [`preview::classify_with`] decides.
pub fn preview(s: &RemoteSession, path: &Path, limits: Limits) -> Preview {
    if s.is_sftp() {
        return crate::sftp_panel::preview(s, path, limits);
    }
    let bytes = remote_bytes(path.as_os_str());
    let out = match s.exec(&preview_cmd(&s.os, &bytes, limits.max_bytes + 3)) {
        Ok(o) => o,
        Err(e) => return Preview::Error(e.message()),
    };
    match out.code {
        Some(0) => {}
        Some(PREVIEW_DIR) => return remote_dir_info(&out.stdout),
        Some(PREVIEW_SPECIAL) => {
            return Preview::Binary {
                size: 0,
                kind: crate::preview::special_file_kind(),
            };
        }
        Some(PREVIEW_MISSING) => return Preview::Error(crate::tr!("파일 없음", "File not found")),
        Some(PREVIEW_BROKEN) => return Preview::Error(crate::tr!("깨진 링크", "Broken link")),
        c => {
            return Preview::Error(first_line(
                &out.stderr,
                &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
            ));
        }
    }
    let nl = out.stdout.iter().position(|&b| b == b'\n');
    let size = nl
        .and_then(|i| std::str::from_utf8(&out.stdout[..i]).ok())
        .and_then(|t| t.trim().parse::<u64>().ok());
    let (Some(nl), Some(size)) = (nl, size) else {
        return Preview::Error(crate::tr!(
            "원격 응답을 해석할 수 없음",
            "Cannot parse the remote response"
        ));
    };
    preview::classify_with(&out.stdout[nl + 1..], size, limits)
}

/// All the bytes of the regular file `path` (links followed), for a caller
/// that must have the whole file or nothing. Nothing is written on the server;
/// here, on Windows, ssh's answer passes through an unnamed temporary file
/// that is deleted when closed, as for every preview
/// ([`crate::session::run_through_files`]). `Ok(None)`: it has more than
/// `limit` bytes.
pub fn read_whole(s: &RemoteSession, path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    if s.is_sftp() {
        return crate::sftp_panel::read_whole(s, path, limit);
    }
    let bytes = remote_bytes(path.as_os_str());
    let max = usize::try_from(limit).unwrap_or(usize::MAX - 1) + 1;
    let out = s
        .exec_long(&preview_cmd(&s.os, &bytes, max))
        .map_err(|e| e.message())?;
    match out.code {
        Some(0) => {}
        Some(PREVIEW_DIR) => return Err(crate::tr!("디렉터리", "Directory")),
        Some(PREVIEW_SPECIAL) => return Err(special_file().into()),
        Some(PREVIEW_MISSING) => return Err(crate::tr!("파일 없음", "File not found")),
        Some(PREVIEW_BROKEN) => return Err(crate::tr!("깨진 링크", "Broken link")),
        c => {
            return Err(first_line(
                &out.stderr,
                &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
            ));
        }
    }
    let bad = || {
        crate::tr!(
            "원격 응답을 해석할 수 없음",
            "Cannot parse the remote response"
        )
    };
    let nl = out
        .stdout
        .iter()
        .position(|&b| b == b'\n')
        .ok_or_else(bad)?;
    let size: u64 = std::str::from_utf8(&out.stdout[..nl])
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .ok_or_else(bad)?;
    let body = out.stdout[nl + 1..].to_vec();
    if size > limit || body.len() as u64 > limit {
        return Ok(None);
    }
    // a part of the file would tell of names that are missing
    if (body.len() as u64) < size {
        return Err(crate::tr!(
            "읽는 동안 파일이 바뀜",
            "The file changed while it was read"
        ));
    }
    Ok(Some(body))
}

/// The preview script counts a directory's entries on the server (unsorted
/// `find -print0`, one NUL per entry whatever the name), capped one past
/// [`REMOTE_DIR_CAP`], so a huge directory never crosses the wire.
fn remote_dir_info(stdout: &[u8]) -> Preview {
    let n = std::str::from_utf8(stdout)
        .ok()
        .and_then(|t| t.trim().parse::<usize>().ok());
    match n {
        Some(n) if n > REMOTE_DIR_CAP => Preview::Info(crate::tr!(
            "원격 디렉터리 · 항목 {REMOTE_DIR_CAP}개 이상",
            "Remote directory · {REMOTE_DIR_CAP}+ items"
        )),
        Some(n) => Preview::Info(crate::tr!(
            "원격 디렉터리 · 항목 {n}개",
            "Remote directory · {n} items"
        )),
        None => Preview::Error(crate::tr!(
            "원격 응답을 해석할 수 없음",
            "Cannot parse the remote response"
        )),
    }
}

/// Is the remote file text (first 8 KiB)? Mirrors the local probe: special
/// files and errors are `Err`.
pub fn probe_text(s: &RemoteSession, path: &Path) -> Result<bool, String> {
    let limits = Limits {
        max_bytes: 8 * 1024,
        ..Limits::PREVIEW
    };
    match preview(s, path, limits) {
        Preview::Text { .. } | Preview::Styled { .. } | Preview::Empty => Ok(true),
        Preview::Binary { kind, .. } if kind == crate::preview::special_file_kind() => {
            Err(special_file().into())
        }
        Preview::Binary { .. } | Preview::Picture(_) => Ok(false),
        Preview::Info(_) => Err(crate::i18n::t("디렉터리", "Directory").into()),
        Preview::Dir { .. } => Err(crate::i18n::t("디렉터리", "Directory").into()),
        Preview::Error(e) => Err(e),
    }
}

/// Content fingerprint of a local file, to tell whether an editor changed it.
/// Always the content hash: length and mtime can be restored by an editor or
/// a tool, so they never decide "unchanged" (an editor that re-saves identical
/// bytes is still not a change).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStamp {
    len: u64,
    hash: u64,
}

fn hash_file(path: &Path) -> std::io::Result<u64> {
    use std::hash::Hasher;
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = std::hash::DefaultHasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finish());
        }
        h.write(&buf[..n]);
    }
}

impl FileStamp {
    pub fn of(path: &Path) -> std::io::Result<FileStamp> {
        Ok(FileStamp {
            len: std::fs::metadata(path)?.len(),
            hash: hash_file(path)?,
        })
    }

    /// Did the content of `path` change since this stamp? Hashes the whole
    /// file (callers run this off the UI thread). A vanished file is an
    /// error.
    pub fn differs(&self, path: &Path) -> std::io::Result<bool> {
        let len = std::fs::metadata(path)?.len();
        Ok(len != self.len || hash_file(path)? != self.hash)
    }
}

/// A private local copy of a remote file.
#[derive(Debug)]
pub struct EditCopy {
    /// The folder of the copy, for this user only
    /// ([`temp_copy`](crate::temp_copy)); removing it removes the copy.
    pub dir: crate::temp_copy::Folder,
    pub local: PathBuf,
    /// Fingerprint of the downloaded copy (only when fetched for editing:
    /// a copy that is only opened is never read in full).
    pub stamp: Option<FileStamp>,
    /// [`remote_stamp`] of the remote file, taken before downloading it
    /// (empty unless fetched for editing).
    pub remote: Vec<u8>,
}

fn scp_run(s: &RemoteSession, argv: Result<Vec<OsString>, String>) -> Result<(), String> {
    let out = s.scp(&argv?).map_err(|e| e.message())?;
    if out.code == Some(0) {
        return Ok(());
    }
    Err(first_line(
        &out.stderr,
        &crate::tr!(
            "scp 종료 코드 {}",
            "scp exit code {}",
            out.code.unwrap_or(-1)
        ),
    ))
}

/// Fingerprint of the remote file `path` (see [`stamp_cmd`]).
pub fn remote_stamp(s: &RemoteSession, path: &Path) -> Result<Vec<u8>, String> {
    let cmd = stamp_cmd(&s.os, &remote_bytes(path.as_os_str()));
    let out = ok_or_stderr(s.exec_long(&cmd).map_err(|e| e.message())?)?;
    if out.stdout.is_empty() {
        return Err(crate::tr!(
            "원격 파일 상태를 알 수 없음",
            "Cannot determine the remote file state"
        ));
    }
    Ok(out.stdout)
}

/// Whether the server says this person may not edit `path` (HDIR-253): the
/// file cannot be read and written, or a file that is not there has a folder
/// that cannot be written. An answer that is not clear is `false`: the edit
/// goes on and fails with its own message.
pub fn edit_denied(s: &RemoteSession, path: &Path) -> Result<bool, String> {
    // (no sudo over SFTP: the save says by itself that it may not write)
    if s.is_sftp() {
        return Ok(false);
    }
    let cmd = crate::sudoedit::remote_probe_cmd(&remote_bytes(path.as_os_str()));
    let out = s.exec(&cmd).map_err(|e| e.message())?;
    Ok(out.code == Some(0) && crate::sudoedit::probe_denied(&out.stdout))
}

/// Download `remote` into a fresh private temp dir (same file name, so
/// extensions keep working) and fingerprint it. `for_edit`: the remote file
/// is stamped first (so a change during the download also counts as a
/// change); a copy that is only opened skips that full read.
pub fn fetch(s: &RemoteSession, remote: &Path, for_edit: bool) -> Result<EditCopy, String> {
    let copy = fetch_in(s, remote, for_edit, &std::env::temp_dir())?;
    crate::temp_copy::close_old_once(&copy.dir);
    Ok(copy)
}

/// [`fetch`] into a new folder of `temp`.
pub(crate) fn fetch_in(
    s: &RemoteSession,
    remote: &Path,
    for_edit: bool,
    temp: &Path,
) -> Result<EditCopy, String> {
    let name = remote
        .file_name()
        .ok_or_else(|| crate::tr!("잘못된 경로", "Invalid path"))?;
    let dir = crate::temp_copy::folder(crate::temp_copy::COPY, temp)
        .map_err(|e| crate::tr!("임시 폴더 생성 실패: {e}", "Cannot create temp folder: {e}"))?;
    let mut remote_st = if for_edit && !s.is_sftp() {
        remote_stamp(s, remote)?
    } else {
        Vec::new()
    };
    let local = dir.path().join(name);
    if s.is_sftp() {
        let never = AtomicBool::new(false);
        let mut file = std::fs::File::create_new(&local)
            .map_err(|e| crate::tr!("임시 파일: {e}", "temp file: {e}"))?;
        let before = if for_edit {
            Some(crate::sftp_ops::facts(s, remote)?)
        } else {
            None
        };
        crate::sftp_panel::download(s, remote, &mut file, &never)?;
        if let Some(before) = before {
            remote_st = crate::sftp_ops::stamp(before, &local)?;
        }
    } else {
        let argv = scp_argv(
            &Endpoint::Remote(&s.target, &remote_bytes(remote.as_os_str())),
            &Endpoint::Local(dir.path()),
            s.scp_mode,
        );
        scp_run(s, argv)?;
    }
    let unreadable = |e: std::io::Error| {
        crate::tr!(
            "내려받은 파일을 읽을 수 없음: {e}",
            "Cannot read the downloaded file: {e}"
        )
    };
    let stamp = if for_edit {
        Some(FileStamp::of(&local).map_err(unreadable)?)
    } else {
        std::fs::metadata(&local).map_err(unreadable)?;
        None
    };
    Ok(EditCopy {
        dir,
        local,
        stamp,
        remote: remote_st,
    })
}

/// A NUL-terminated absolute path printed by a remote command.
fn nul_path(out: &CmdOutput) -> Result<Vec<u8>, String> {
    let end = out.stdout.iter().position(|&b| b == 0).unwrap_or(0);
    if end == 0 || out.stdout[0] != b'/' {
        return Err(crate::tr!(
            "원격 경로를 알 수 없음",
            "Cannot determine the remote path"
        ));
    }
    Ok(out.stdout[..end].to_vec())
}

/// Upload `local` over `remote` without ever truncating it and keeping its
/// mode:
/// 1. resolve `remote` physically (a symlink is followed, so the link itself
///    survives and the temp lands next to the real file);
/// 2. `mktemp` creates an exclusive mode-600 `.hdir-edit.XXXXXX` there;
/// 3. scp onto that exact path;
/// 4. [`replace_cmd`] checks the original still matches `expect` (its
///    [`remote_stamp`] when it was downloaded), verifies the size, applies
///    the original's group and mode and
///    `mv`s it over (hard-linked files are rewritten in place instead).
///
/// On failure the remote temp file is removed and the original is untouched
/// (a failed in-place write of a hard-linked file is restored from a backup),
/// except when the original belongs to another user or restoring failed:
/// then the temp file (and the backup) stay, named in the error.
pub fn upload_replace(
    s: &RemoteSession,
    local: &Path,
    remote: &Path,
    expect: &[u8],
) -> Result<(), String> {
    if s.is_sftp() {
        return crate::sftp_ops::upload(s, local, remote, expect);
    }
    let size = std::fs::metadata(local)
        .map_err(|e| {
            crate::tr!(
                "편집한 파일을 읽을 수 없음: {e}",
                "Cannot read the edited file: {e}"
            )
        })?
        .len();
    let phys = nul_path(&run_ok(s, &resolve_cmd(&remote_bytes(remote.as_os_str())))?)?;
    let dir = phys
        .iter()
        .rposition(|&b| b == b'/')
        .map_or(&b"/"[..], |i| if i == 0 { &b"/"[..] } else { &phys[..i] });
    let made = s.exec(&mktemp_cmd(&s.os, dir)).map_err(|e| e.message())?;
    if made.code == Some(UNSAFE_DIR) {
        return Err(crate::tr!(
            "다른 사용자가 쓸 수 있는 디렉터리라 저장하지 않음 (sticky 아님)",
            "Not saved: a directory other users can write to (not sticky)"
        ));
    }
    let tmp_b = nul_path(&ok_or_stderr(made)?)?;
    let argv = scp_argv(
        &Endpoint::Local(local),
        &Endpoint::Remote(&s.target, &tmp_b),
        s.scp_mode,
    );
    let tmp_s = String::from_utf8_lossy(&tmp_b).into_owned();
    // Errors that leave the remote temp file in place on purpose.
    let mut keep_tmp = false;
    let res = scp_run(s, argv).and_then(|()| {
        let out = s
            .exec_long(&replace_cmd(&s.os, &tmp_b, &phys, size, expect))
            .map_err(|e| e.message())?;
        match out.code {
            Some(0) => Ok(()),
            Some(REPLACE_NOT_OWNER) => {
                keep_tmp = true;
                Err(crate::tr!(
                    "원격 파일의 소유자가 달라 교체하지 않음 (원격 임시 파일: {tmp_s})",
                    "Not replaced: the remote file has a different owner (remote temp file: {tmp_s})"
                ))
            }
            Some(REPLACE_SIZE) => Err(crate::tr!("업로드된 파일 크기가 맞지 않음", "Uploaded file size does not match")),
            Some(REPLACE_CHANGED) => Err(crate::tr!("편집하는 동안 원격 파일이 바뀌어 교체하지 않음", "Not replaced: the remote file changed during editing")),
            Some(REPLACE_GROUP) => Err(crate::tr!("원격 파일의 그룹을 유지할 수 없어 교체하지 않음", "Not replaced: cannot keep the remote file group")),
            Some(REPLACE_RESTORED) => Err(crate::tr!("원격 파일 쓰기 실패, 원본을 복원함", "Remote write failed, original restored")),
            Some(REPLACE_BACKUP_KEPT) => {
                keep_tmp = true;
                let bak = out.stdout.split(|&b| b == 0).next().unwrap_or_default();
                Err(crate::tr!(
                    "원격 파일 쓰기와 복원 모두 실패 (원본 백업: {}, 원격 임시 파일: {tmp_s})",
                    "Remote write and restore both failed (original backup: {}, remote temp file: {tmp_s})",
                    String::from_utf8_lossy(bak)
                ))
            }
            c => Err(first_line(
                &out.stderr,
                &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
            )),
        }
    });
    if res.is_err() && !keep_tmp {
        // Best effort: the session may be gone.
        let _ = s.exec(&rm_file_cmd(&tmp_b));
    }
    res
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::testutil::{FakeCmd, FakeStreamCmd, code, fail, ok, session};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn permission_changes_have_no_short_time_limit_and_stop_when_cancelled() {
        let paths = [PathBuf::from("/srv/a")];
        let go = AtomicBool::new(false);
        let f = FakeCmd::new(|_| ok(""));
        let s = session(f.clone());
        chmod(&s, 0o755, true, &paths, &go).unwrap();
        chown(&s, "me", true, &paths, &go).unwrap();
        toggle_exec(&s, &paths, &go).unwrap();
        super::symlink(&s, Path::new("a"), Path::new("/srv/l"), &go).unwrap();
        assert_eq!(f.cancellable.lock().unwrap().len(), 4, "not the 30 s kind");
        // cancelled before it starts: nothing is sent
        let stop = AtomicBool::new(true);
        let e = chmod(&s, 0o755, true, &paths, &stop).unwrap_err();
        assert_eq!(e, crate::session::cancelled_msg());
        assert_eq!(f.cancellable.lock().unwrap().len(), 4);
    }

    #[test]
    fn a_cancel_between_two_batches_sends_no_more_and_keeps_an_earlier_error() {
        // names long enough for more than one command
        let paths: Vec<PathBuf> = (0..4000)
            .map(|i| PathBuf::from(format!("/srv/{i:04}{}", "x".repeat(200))))
            .collect();
        for (code, want) in [(0, crate::session::cancelled_msg()), (1, "denied")] {
            let stop = Arc::new(AtomicBool::new(false));
            let set = Arc::clone(&stop);
            let f = FakeCmd::new(move |_| {
                set.store(true, Ordering::Relaxed);
                CmdOutput {
                    code: Some(code),
                    stdout: Vec::new(),
                    stderr: b"denied".to_vec(),
                }
            });
            let s = session(f.clone());
            let e = chmod(&s, 0o644, false, &paths, &stop).unwrap_err();
            assert_eq!(e, want);
            assert_eq!(f.remote_cmds().len(), 1, "one batch, then stopped");
        }
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn names_are_validated() {
        for bad in ["", ".", "..", "a/b", "a\0b", "/"] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        for good in [
            "a b",
            "it's",
            "-x",
            "한글",
            "line\nbreak",
            "\"q\"",
            ".hidden",
        ] {
            assert!(validate_name(good).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn mkdir_runs_a_quoted_plain_mkdir() {
        let f = FakeCmd::new(|_| ok(""));
        let s = session(Arc::clone(&f));
        let got = mkdir(&s, &p("/srv/it's dir"), "한글 \"x\"\n-lead").unwrap();
        assert_eq!(got, p("/srv/it's dir/한글 \"x\"\n-lead"));
        assert_eq!(
            f.remote_cmds(),
            vec!["mkdir -- '/srv/it'\\''s dir/한글 \"x\"\n-lead'".to_string()]
        );
    }

    #[test]
    fn mkdir_failure_carries_stderr_and_bad_names_never_reach_ssh() {
        let f = FakeCmd::new(|_| fail(1, "mkdir: cannot create directory 'x': File exists\n"));
        let s = session(Arc::clone(&f));
        let e = mkdir(&s, &p("/srv"), "x").unwrap_err();
        assert!(e.contains("File exists"), "{e}");
        assert!(mkdir(&s, &p("/srv"), "a/b").is_err());
        assert_eq!(f.remote_cmds().len(), 1);
    }

    #[test]
    fn mkdir_on_a_dead_session_reports_the_reconnect_hint() {
        let f = FakeCmd::new(|_| code(255));
        let s = session(f);
        assert_eq!(
            mkdir(&s, &p("/srv"), "x").unwrap_err(),
            crate::session::disconnected_msg()
        );
    }

    #[test]
    fn rename_checks_target_and_moves_without_clobbering() {
        let f = FakeCmd::new(|_| ok(""));
        let s = session(Arc::clone(&f));
        let to = rename(&s, &p("/srv/old name"), "new'name").unwrap();
        assert_eq!(to, p("/srv/new'name"));
        assert_eq!(
            f.remote_cmds(),
            vec![
                String::from_utf8(crate::remote::rename_cmd(
                    b"/srv/old name",
                    b"/srv/new'name"
                ))
                .unwrap()
            ]
        );
    }

    /// What was made is looked at in the command that made it.
    #[cfg(unix)]
    #[test]
    fn what_was_made_is_told_by_the_same_command() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let s = crate::testutil::local_session(&home);
        let ino = |p: &Path| {
            use std::os::unix::fs::MetadataExt;
            let m = std::fs::symlink_metadata(p).unwrap();
            Some((m.dev(), m.ino()))
        };
        let (d, seen) = mkdir_seen(&s, &home, "-새 'd'", true).unwrap();
        let seen = seen.expect("looked at");
        assert!(seen.dir && seen.id == ino(&d));
        let (f, seen) = new_file_seen(&s, &d, "a b", true).unwrap();
        let seen = seen.expect("looked at");
        assert!(seen.file && seen.empty && seen.id == ino(&f));
        let was = ino(&f);
        let (to, seen) = rename_seen(&s, &f, "c\nd", true).unwrap();
        assert_eq!(seen.expect("looked at").id, was);
        assert_eq!(ino(&to), was);
        // what is there already is told as ever, and not looked at
        assert!(mkdir_seen(&s, &home, "-새 'd'", true).is_err());
        let e = new_file_seen(&s, &d, "c\nd", true).unwrap_err();
        assert!(e.contains("이미 존재함"), "{e}");

        let f = FakeCmd::new(|_| ok(""));
        let fake = session(Arc::clone(&f));
        // (an answer that says nothing of it is no failure)
        assert_eq!(mkdir_seen(&fake, &p("/srv"), "x", true).unwrap().1, None);
        let sent = f.remote_cmds();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0].starts_with("mkdir -- '/srv/x' || exit $?; "),
            "{sent:?}"
        );
    }

    /// `mv -n` may leave the item, and end well, when the name was taken
    /// after the check (coreutils 9.1, busybox, macOS).
    #[cfg(unix)]
    #[test]
    fn a_rename_that_mv_did_not_do_is_no_rename() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        crate::testutil::server_program(&home, "mv", "exit 0");
        let s = crate::testutil::local_session(&home);
        std::fs::write(home.join("a"), "1").unwrap();
        let e = rename(&s, &home.join("a"), "b").unwrap_err();
        assert!(e.contains("이미 존재함"), "{e}");
    }

    #[test]
    fn rename_onto_an_existing_name_is_an_error() {
        let f = FakeCmd::new(|_| code(crate::remote::RENAME_EXISTS));
        let s = session(f);
        assert_eq!(rename(&s, &p("/srv/a"), "b").unwrap_err(), "이미 존재함: b");
        assert!(rename(&s, &p("/srv/a"), "../b").is_err());
    }

    #[test]
    fn rmdir_runs_plain_rmdir() {
        let f = FakeCmd::new(|_| ok(""));
        let s = session(Arc::clone(&f));
        rmdir(&s, &p("/srv/-d")).unwrap();
        assert_eq!(f.remote_cmds(), vec!["rmdir -- '/srv/-d'".to_string()]);
        let f = FakeCmd::new(|_| fail(1, "rmdir: failed: Directory not empty\n"));
        let s = session(f);
        assert!(rmdir(&s, &p("/srv/d")).unwrap_err().contains("not empty"));
    }

    #[test]
    fn many_long_names_go_in_runs_that_one_ssh_call_can_carry() {
        use crate::remote::{WRAPPED_BUDGET, login_safe_len};
        let f = FakeCmd::new(|_| ok(""));
        let s = session(Arc::clone(&f));
        // 20 Hangul syllables: 60 bytes, 240 once wrapped
        let names: Vec<OsString> = (0..3000)
            .map(|i| OsString::from(format!("{}{i}", "한".repeat(20))))
            .collect();
        delete(&s, &p("/srv/data"), &names).unwrap();
        let all = f.remote_cmds();
        assert!(
            all.iter()
                .all(|c| login_safe_len(c.as_bytes()) <= WRAPPED_BUDGET)
        );
        // the removals (the checks of every name ran before them)
        let cmds: Vec<&String> = all.iter().filter(|c| c.contains("rm -rf")).collect();
        assert!(cmds.len() > 1, "one command would be too long");
        assert!(all.len() > cmds.len(), "checked first");
        let mut seen = 0;
        for c in &cmds {
            assert!(
                login_safe_len(c.as_bytes()) <= WRAPPED_BUDGET,
                "{}",
                c.len()
            );
            seen += c
                .matches("한한한한한한한한한한한한한한한한한한한한")
                .count();
        }
        // as often as one name alone is named in its script
        let one = crate::remote::delete_cmd(b"/srv/data", &["한".repeat(20).as_bytes()]);
        let per = String::from_utf8(one)
            .unwrap()
            .matches("한한한한한한한한한한한한한한한한한한한한")
            .count();
        assert_eq!(seen, names.len() * per, "every name, in one run");
        for (i, n) in names.iter().enumerate().step_by(97) {
            let q = format!("'{}'", n.to_string_lossy());
            let runs = cmds.iter().filter(|c| c.contains(&q)).count();
            assert_eq!(runs, 1, "name {i}");
        }
        // chmod and the like too
        let f = FakeCmd::new(|_| ok(""));
        let s = session(Arc::clone(&f));
        let paths: Vec<PathBuf> = names.iter().map(|n| p("/srv/data").join(n)).collect();
        chmod(&s, 0o644, false, &paths, &AtomicBool::new(false)).unwrap();
        let cmds = f.remote_cmds();
        assert!(cmds.len() > 1);
        assert!(
            cmds.iter()
                .all(|c| login_safe_len(c.as_bytes()) <= WRAPPED_BUDGET)
        );
    }

    #[test]
    fn a_failing_run_of_a_batch_still_lets_the_others_run_and_is_reported() {
        let n = std::sync::atomic::AtomicUsize::new(0);
        let f = FakeCmd::new(move |_| {
            if n.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                fail(1, "chmod: denied\n")
            } else {
                ok("")
            }
        });
        let s = session(Arc::clone(&f));
        let paths: Vec<PathBuf> = (0..3000)
            .map(|i| p("/srv").join(format!("{}{i}", "한".repeat(20))))
            .collect();
        let err = chmod(&s, 0o644, false, &paths, &AtomicBool::new(false)).unwrap_err();
        assert!(err.contains("denied"), "{err}");
        assert!(f.remote_cmds().len() > 1, "the other runs ran");
    }

    #[test]
    fn edit_denied_asks_the_server_and_trusts_only_a_clear_no() {
        let answer = |out: crate::session::CmdOutput| {
            let f = FakeCmd::new(move |_| out.clone());
            let s = session(Arc::clone(&f));
            (edit_denied(&s, &p("/srv/한글 'q\"/a b")), f.remote_cmds())
        };
        let (r, cmds) = answer(ok("HDIR_ACCESS=N\n"));
        assert_eq!(r, Ok(true));
        assert_eq!(cmds.len(), 1);
        assert!(cmds[0].contains("/srv/한글 '\\''q\"/a b"), "{cmds:?}");
        assert_eq!(answer(ok("HDIR_ACCESS=W\n")).0, Ok(false));
        assert_eq!(answer(ok("")).0, Ok(false));
        assert_eq!(answer(code(1)).0, Ok(false), "a failed probe goes on");
    }

    #[test]
    fn a_big_delete_checks_every_name_before_removing_any() {
        let names: Vec<OsString> = (0..3000)
            .map(|i| OsString::from(format!("{}{i}", "한".repeat(20))))
            .collect();
        // the server refuses the last check: nothing may have been removed
        let f = FakeCmd::new(|a| {
            let c = crate::testutil::remote_cmd(a).unwrap_or("");
            if c.contains("2999'") && !c.contains("rm -rf") {
                code(DELETE_PROTECTED)
            } else {
                ok("")
            }
        });
        let s = session(Arc::clone(&f));
        assert!(delete(&s, &p("/srv/data"), &names).is_err());
        assert!(
            f.remote_cmds().iter().all(|c| !c.contains("rm -rf")),
            "nothing removed"
        );
        // all checks pass, the second removal fails: how far it got
        let f = FakeCmd::new(|a| {
            let c = crate::testutil::remote_cmd(a).unwrap_or("");
            if c.contains("rm -rf") && c.contains("2999'") {
                fail(1, "rm: busy\n")
            } else {
                ok("")
            }
        });
        let s = session(Arc::clone(&f));
        crate::i18n::set_lang(crate::i18n::Lang::En);
        let e = delete(&s, &p("/srv/data"), &names).unwrap_err();
        assert!(
            e.starts_with("Stopped after deleting at least ") && e.ends_with("of 3000: rm: busy"),
            "{e}"
        );
        // one command's worth: one script, as before
        let f = FakeCmd::new(|_| ok(""));
        let s = session(Arc::clone(&f));
        delete(&s, &p("/srv/data"), &names[..3]).unwrap();
        assert_eq!(f.remote_cmds().len(), 1);
    }

    /// A delete of `names` on a worker, as the app does it.
    struct Deleting {
        worker: std::thread::JoinHandle<Result<(), String>>,
        cancel: Arc<AtomicBool>,
        ends: Arc<std::sync::Mutex<Vec<End>>>,
    }

    fn deleting(s: &Arc<RemoteSession>, names: &[OsString]) -> Deleting {
        let (s, names) = (Arc::clone(s), names.to_vec());
        let cancel = Arc::new(AtomicBool::new(false));
        let ends = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (stop, told) = (Arc::clone(&cancel), Arc::clone(&ends));
        let worker =
            std::thread::spawn(move || delete_telling(&s, &p("/srv/data"), &names, &stop, &told));
        Deleting {
            worker,
            cancel,
            ends,
        }
    }

    impl Deleting {
        fn end(self) -> (Result<(), String>, Vec<End>) {
            let result = self.worker.join().unwrap();
            let ends = self.ends.lock().unwrap().clone();
            (result, ends)
        }
    }

    /// What [`crate::session::CMD_TIMEOUT`] ends after 30 seconds is `run`; a
    /// big folder takes longer, and the server went on with it.
    #[test]
    fn a_delete_may_take_long_and_can_be_stopped() {
        let names = ["a", "b"].map(OsString::from);
        let f = FakeStreamCmd::new();
        let child = f.child();
        let s = f.session();
        let delete = deleting(&s, &names);
        child.end(Some(0));
        assert_eq!(delete.end(), (Ok(()), vec![End::Gone; 2]));
        assert!(f.remote_cmds()[0].contains("rm -rf --"));

        let f = FakeStreamCmd::new();
        let entered = f.entered();
        let child = f.child();
        let s = f.session();
        let delete = deleting(&s, &names);
        (entered.recv_timeout(Duration::from_secs(20))).expect("no stream");
        delete.cancel.store(true, Ordering::SeqCst);
        child.wait_killed();
        let (result, ends) = delete.end();
        let why = result.unwrap_err();
        assert!(
            why.contains("삭제를 취소함") && why.contains("지워졌을 수 있음"),
            "{why}"
        );
        assert_eq!(ends, [End::Partly; 2]);
        assert!(s.is_alive(), "the connection is not lost by it");
    }

    #[test]
    fn a_delete_stopped_between_two_commands_leaves_the_rest_alone() {
        // (as many names as two commands take)
        let names: Vec<OsString> = (0..4000)
            .map(|i| OsString::from(format!("{i:04}{}", "한".repeat(20))))
            .collect();
        let f = FakeStreamCmd::new();
        let first = f.child();
        let s = f.session();
        let delete = deleting(&s, &names);
        // it ends well, and by then the user has stopped it
        delete.cancel.store(true, Ordering::SeqCst);
        first.end(Some(0));
        let (result, ends) = delete.end();
        let why = result.unwrap_err();
        assert!(why.contains("삭제를 취소함"), "{why}");
        assert!(f.remote_cmds().len() <= 1, "a second one was started");
        assert!(ends.len() < names.len());
    }

    #[test]
    fn a_delete_whose_connection_ends_marks_the_session_dead() {
        let f = FakeStreamCmd::new();
        let child = f.child();
        let s = f.session();
        let delete = deleting(&s, &[OsString::from("a")]);
        child.end(Some(255));
        let lost = Err(crate::session::disconnected_msg().to_string());
        assert_eq!(delete.end(), (lost, vec![End::Partly]));
        assert!(!s.is_alive());
    }

    #[test]
    fn delete_sends_one_script_with_quoted_names() {
        let f = FakeCmd::new(|_| ok(""));
        let s = session(Arc::clone(&f));
        let names: Vec<OsString> = ["a b", "it's", "-r", "x\ny", "한글"]
            .map(OsString::from)
            .to_vec();
        delete(&s, &p("/srv/data"), &names).unwrap();
        let refs: Vec<&[u8]> = vec![
            "a b".as_bytes(),
            "it's".as_bytes(),
            "-r".as_bytes(),
            "x\ny".as_bytes(),
            "한글".as_bytes(),
        ];
        let want = String::from_utf8(crate::remote::delete_cmd(b"/srv/data", &refs)).unwrap();
        assert_eq!(f.remote_cmds(), vec![want]);
    }

    #[test]
    fn delete_rejects_bad_arguments_without_running_anything() {
        let cases: Vec<(&str, Vec<&str>, &str)> = vec![
            ("/srv", vec![""], "empty name"),
            ("/srv", vec!["."], "dot"),
            ("/srv", vec![".."], "dotdot"),
            ("/srv", vec!["a/b"], "slash in name"),
            ("/srv", vec!["a", ".."], "dotdot among others"),
            ("/srv", vec![], "nothing selected"),
            ("srv", vec!["a"], "relative cwd"),
            ("", vec!["a"], "empty cwd"),
        ];
        for (cwd, names, why) in cases {
            let f = FakeCmd::new(|_| ok(""));
            let s = session(Arc::clone(&f));
            let names: Vec<OsString> = names.into_iter().map(OsString::from).collect();
            assert!(delete(&s, &p(cwd), &names).is_err(), "{why}");
            assert!(f.remote_cmds().is_empty(), "{why}: nothing may run");
        }
    }

    #[test]
    fn delete_maps_the_scripts_refusal_codes() {
        for (c, want) in [
            (42, "홈 디렉터리(또는 상위)"),
            (40, "홈 디렉터리를 알 수 없음"),
            (41, "현재 경로를 확인할 수 없음"),
        ] {
            let s = session(FakeCmd::new(move |_| code(c)));
            let e = delete(&s, &p("/srv"), &[OsString::from("a")]).unwrap_err();
            assert!(e.starts_with("삭제 거부") && e.contains(want), "{c}: {e}");
        }
    }

    #[test]
    fn delete_reports_rm_failure() {
        let f = FakeCmd::new(|_| fail(1, "rm: cannot remove '/srv/a': Permission denied\n"));
        let e = delete(&session(f), &p("/srv"), &[OsString::from("a")]).unwrap_err();
        assert!(e.contains("Permission denied"), "{e}");
    }

    // The real script, run by a local sh against a real directory tree.

    use crate::testutil::local_session;
    use std::os::unix::fs::symlink;

    /// root/a/home/u (= $HOME, with a file), root/a/plain, root/work/{link ->
    /// a/home, up -> a, homelink -> a/home/u, plain}.
    fn home_tree() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let home = root.join("a/home/u");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("keep.txt"), "x").unwrap();
        let work = root.join("work");
        std::fs::create_dir_all(work.join("plain")).unwrap();
        std::fs::create_dir_all(root.join("a/plain")).unwrap(); // = work/up/plain
        symlink(root.join("a/home"), work.join("link")).unwrap();
        symlink(root.join("a"), work.join("up")).unwrap();
        symlink(&home, work.join("homelink")).unwrap();
        (t, home, work)
    }

    #[test]
    fn delete_script_refuses_the_home_and_its_parents_reached_through_symlinks() {
        let (_t, home, work) = home_tree();
        let s = local_session(&home);
        let one = |n: &str| vec![OsString::from(n)];
        // home itself / its parent, named through a symlinked cwd
        for (cwd, name) in [
            (work.join("link"), "u"),
            (work.join("up"), "home"),
            (work.join("up/home"), "u"),
        ] {
            let e = delete(&s, &cwd, &one(name)).unwrap_err();
            assert!(e.starts_with("삭제 거부"), "{cwd:?}/{name}: {e}");
            assert!(home.join("keep.txt").exists(), "{cwd:?}/{name}");
        }
        // ... including among other, harmless names
        let names = vec![OsString::from("plain"), OsString::from("home")];
        assert!(delete(&s, &work.join("up"), &names).is_err());
        assert!(
            work.join("up/plain").exists(),
            "nothing is removed on refusal"
        );
        assert!(home.join("keep.txt").exists());
    }

    #[test]
    fn delete_script_removes_a_symlink_as_a_link_and_children_of_the_home() {
        let (_t, home, work) = home_tree();
        let s = local_session(&home);
        // links to the home / its parent are only unlinked
        let names: Vec<OsString> = ["link", "up", "homelink"].map(OsString::from).to_vec();
        delete(&s, &work, &names).expect("links are removed as links");
        assert!(!work.join("link").exists() && !work.join("up").exists());
        assert!(std::fs::symlink_metadata(work.join("homelink")).is_err());
        assert!(home.join("keep.txt").exists(), "link targets untouched");
        // a child of the home is fine
        delete(&s, &home, &[OsString::from("keep.txt")]).unwrap();
        assert!(!home.join("keep.txt").exists());
        assert!(home.exists());
    }

    #[test]
    fn delete_script_refuses_without_a_resolvable_home_or_cwd() {
        let (_t, home, work) = home_tree();
        for bad_home in [PathBuf::new(), home.join("nope")] {
            let s = local_session(&bad_home);
            assert!(delete(&s, &work, &[OsString::from("plain")]).is_err());
            assert!(work.join("plain").exists(), "{bad_home:?}");
        }
        let s = local_session(&home);
        let e = delete(&s, &work.join("missing"), &[OsString::from("x")]).unwrap_err();
        assert!(e.starts_with("삭제 거부"), "{e}");
    }

    #[test]
    fn delete_script_handles_odd_names_and_the_root_directory() {
        let (_t, home, work) = home_tree();
        let s = local_session(&home);
        let odd = ["a b", "it's", "-r", "x\ny", "한글", "*"];
        for n in odd {
            std::fs::write(work.join(n), "1").unwrap();
        }
        std::fs::write(work.join("survivor"), "1").unwrap();
        let names: Vec<OsString> = odd.map(OsString::from).to_vec();
        delete(&s, &work, &names).unwrap();
        for n in odd {
            assert!(std::fs::symlink_metadata(work.join(n)).is_err(), "{n:?}");
        }
        assert!(work.join("survivor").exists(), "glob name did not expand");
        // "/" as cwd: the target is /name, not //name, and "/" itself is
        // refused (the checks alone, which delete nothing)
        let first = std::os::unix::ffi::OsStrExt::as_bytes(work.iter().nth(1).unwrap());
        let refused = DELETE_PROTECTED;
        for (name, code) in [(&b"not-here-zz"[..], 0), (first, refused), (b"", refused)] {
            let out = s.exec(&crate::remote::delete_check_cmd(b"/", &[name]));
            assert_eq!(out.unwrap().code, Some(code), "{name:?}");
        }
    }

    /// work/a and work/"a\n", each holding `f` (the trailing newline must not
    /// be lost by `$(pwd -P)`).
    fn newline_twins() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let work = std::fs::canonicalize(t.path()).unwrap().join("work");
        for d in ["a", "a\n"] {
            std::fs::create_dir_all(work.join(d)).unwrap();
            std::fs::write(work.join(d).join("f"), "keep").unwrap();
        }
        (t, work)
    }

    #[test]
    fn delete_script_keeps_a_trailing_newline_of_the_cwd() {
        let (_t, work) = newline_twins();
        let s = local_session(&work);
        delete(&s, &work.join("a\n"), &[OsString::from("f")]).unwrap();
        assert!(!work.join("a\n/f").exists(), "the named file is removed");
        assert!(
            work.join("a/f").exists(),
            "its twin without newline is kept"
        );
    }

    #[test]
    fn delete_script_refuses_a_home_reached_by_a_name_ending_in_newline() {
        let (_t, work) = newline_twins();
        // $HOME = work/"a\n": deleting work/"a\n" is refused, work/a is not
        // the home and may go
        let s = local_session(&work.join("a\n"));
        assert!(delete(&s, &work, &[OsString::from("a\n")]).is_err());
        assert!(work.join("a\n/f").exists());
        delete(&s, &work, &[OsString::from("a")]).unwrap();
        assert!(!work.join("a").exists());
    }

    // ---- HDIR-39: preview / probe ----

    use crate::preview::{Limits, Preview};

    /// Answers a preview command with `size\nbody`.
    fn serving(size: u64, body: &'static [u8]) -> Arc<FakeCmd> {
        FakeCmd::new(move |_| {
            let mut o = crate::session::CmdOutput {
                code: Some(0),
                ..Default::default()
            };
            o.stdout = format!("{size}\n").into_bytes();
            o.stdout.extend_from_slice(body);
            o
        })
    }

    #[test]
    fn preview_reads_head_and_classifies_text() {
        let f = serving(12, b"hello\nworld\n");
        let s = session(Arc::clone(&f));
        let got = preview(&s, &p("/srv/a b.txt"), Limits::PREVIEW);
        assert_eq!(
            got,
            Preview::Text {
                lines: vec!["hello".into(), "world".into()],
                truncated: false
            }
        );
        let want = crate::remote::preview_cmd(
            &crate::remote::RemoteOs::Linux,
            b"/srv/a b.txt",
            Limits::PREVIEW.max_bytes + 3,
        );
        assert_eq!(f.remote_cmds(), vec![String::from_utf8(want).unwrap()]);
    }

    #[test]
    fn preview_of_a_bigger_file_is_marked_truncated_and_viewer_reads_4_mib() {
        let f = serving(9_000_000, b"line\n");
        let s = session(Arc::clone(&f));
        match preview(&s, &p("/srv/big"), Limits::VIEWER) {
            Preview::Text { truncated, .. } => assert!(truncated),
            other => panic!("{other:?}"),
        }
        assert!(f.remote_cmds()[0].contains("head -c 4194307 -- '/srv/big'"));
    }

    #[test]
    fn a_whole_file_is_all_its_bytes_or_nothing() {
        let name = "/srv/it's 한 \"q\"/.env";
        let f = serving(4, b"A=1\n");
        let s = session(Arc::clone(&f));
        assert_eq!(read_whole(&s, &p(name), 4), Ok(Some(b"A=1\n".to_vec())));
        assert!(f.remote_cmds()[0].contains("head -c 5 -- '/srv/it'\\''s 한 \"q\"/.env'"));
        assert_eq!(read_whole(&s, &p(name), 3), Ok(None));
        // limited like a transfer, as other whole-file reads are
        assert_eq!(f.transfers.lock().unwrap().len(), 2);
        // grown past the limit since its size was taken
        let f = serving(2, b"A=1\n");
        assert_eq!(read_whole(&session(f), &p(name), 3), Ok(None));
        // cut short: never taken for the file
        let f = serving(9, b"A=1\n");
        assert!(read_whole(&session(f), &p(name), 100).is_err());
    }

    #[test]
    fn preview_binary_and_empty() {
        let f = serving(4, b"\x00\x01\x02\x03");
        assert!(matches!(
            preview(&session(f), &p("/b"), Limits::PREVIEW),
            Preview::Binary { size: 4, .. }
        ));
        let f = serving(0, b"");
        assert_eq!(
            preview(&session(f), &p("/e"), Limits::PREVIEW),
            Preview::Empty
        );
    }

    #[test]
    fn preview_special_missing_broken_and_failures() {
        let by = |c: i32, err: &'static str| {
            let f = FakeCmd::new(move |_| fail(c, err));
            preview(&session(f), &p("/x"), Limits::PREVIEW)
        };
        assert_eq!(
            by(21, ""),
            Preview::Binary {
                size: 0,
                kind: "특수 파일"
            }
        );
        assert_eq!(by(22, ""), Preview::Error("파일 없음".into()));
        assert_eq!(by(23, ""), Preview::Error("깨진 링크".into()));
        assert_eq!(
            by(1, "wc: /x: Permission denied\n"),
            Preview::Error("wc: /x: Permission denied".into())
        );
        assert_eq!(
            by(255, ""),
            Preview::Error(crate::session::disconnected_msg().into())
        );
    }

    #[test]
    fn preview_of_a_remote_dir_counts_entries_on_the_server() {
        let f = FakeCmd::new(|_| CmdOutput {
            code: Some(20),
            stdout: b"       2\n".to_vec(),
            stderr: Vec::new(),
        });
        assert_eq!(
            preview(&session(Arc::clone(&f)), &p("/srv/d"), Limits::PREVIEW),
            Preview::Info("원격 디렉터리 · 항목 2개".into())
        );
        assert_eq!(f.remote_cmds().len(), 1, "no listing round trip");
    }

    #[test]
    fn preview_of_a_huge_remote_dir_stops_at_the_cap() {
        let over = format!("{}\n", crate::remote::REMOTE_DIR_CAP + 1);
        let f = FakeCmd::new(move |_| CmdOutput {
            code: Some(20),
            stdout: over.clone().into_bytes(),
            stderr: Vec::new(),
        });
        assert_eq!(
            preview(&session(f), &p("/srv/d"), Limits::PREVIEW),
            Preview::Info("원격 디렉터리 · 항목 10000개 이상".into())
        );
        let bad = FakeCmd::new(|_| CmdOutput {
            code: Some(20),
            stdout: b"?\n".to_vec(),
            stderr: Vec::new(),
        });
        assert_eq!(
            preview(&session(bad), &p("/srv/d"), Limits::PREVIEW),
            Preview::Error("원격 응답을 해석할 수 없음".into())
        );
    }

    #[test]
    fn real_dir_preview_counts_odd_names_once_and_hidden_ones_too() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        std::fs::create_dir(&d).unwrap();
        for n in ["a b", "two\nlines", ".hidden", "한글"] {
            std::fs::write(d.join(n), "x").unwrap();
        }
        std::fs::create_dir(d.join("sub")).unwrap();
        let s = local_session(t.path());
        assert_eq!(
            preview(&s, &d, Limits::PREVIEW),
            Preview::Info("원격 디렉터리 · 항목 5개".into())
        );
        let empty = t.path().join("e");
        std::fs::create_dir(&empty).unwrap();
        assert_eq!(
            preview(&s, &empty, Limits::PREVIEW),
            Preview::Info("원격 디렉터리 · 항목 0개".into())
        );
    }

    #[test]
    fn real_dir_preview_of_an_unreadable_dir_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("locked");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("f"), "x").unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o300)).unwrap();
        let readable = std::fs::read_dir(&d).is_ok(); // root reads anything
        let got = preview(&local_session(t.path()), &d, Limits::PREVIEW);
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        if !readable {
            assert!(
                matches!(got, Preview::Error(ref e) if e.contains("permission denied")),
                "{got:?}"
            );
        }
    }

    #[test]
    fn probe_text_follows_the_first_chunk() {
        assert_eq!(probe_text(&session(serving(3, b"abc")), &p("/t")), Ok(true));
        assert_eq!(probe_text(&session(serving(0, b"")), &p("/t")), Ok(true));
        assert_eq!(
            probe_text(&session(serving(2, b"\x00\x00")), &p("/t")),
            Ok(false)
        );
        let sp = FakeCmd::new(|_| code(21));
        assert_eq!(
            probe_text(&session(sp), &p("/t")),
            Err("특수 파일은 열 수 없음".into())
        );
        let missing = FakeCmd::new(|_| code(22));
        assert!(probe_text(&session(missing), &p("/t")).is_err());
        let f = serving(3, b"abc");
        let s = session(Arc::clone(&f));
        let _ = probe_text(&s, &p("/t"));
        assert!(f.remote_cmds()[0].contains("head -c 8195 -- '/t'"));
    }

    // ---- HDIR-40: download / upload / stamp ----

    use crate::remote::ScpMode;
    use crate::testutil::session_mode;
    use std::os::unix::fs::PermissionsExt;

    type Uploads = Arc<std::sync::Mutex<Vec<(String, String)>>>;

    /// What the fake answers to a stamp command.
    const STAMP: &[u8] = b"7 99 3 1234 3";

    /// Inverse of `sh_quote` for a single quoted word.
    fn unquote(q: &str) -> String {
        q.strip_prefix('\'')
            .and_then(|r| r.strip_suffix('\''))
            .unwrap()
            .replace("'\\''", "'")
    }

    /// An ssh/scp fake: downloads create `<dest dir>/<basename>` with
    /// `body`; uploads (destination starts with the host) are recorded with
    /// the local file's content at that moment. The resolve script answers
    /// `phys` (default: the path asked for), mktemp answers its template with
    /// `Ab12Cd`, and the replace script answers `mv_result`.
    fn scp_fake_at(
        body: &'static str,
        up_result: crate::session::CmdOutput,
        mv_result: crate::session::CmdOutput,
        phys: Option<&'static str>,
    ) -> (Arc<FakeCmd>, Uploads) {
        let uploads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let up = Arc::clone(&uploads);
        let f = FakeCmd::new(move |a| {
            if a[0] == "scp" {
                let (src, dst) = (&a[a.len() - 2], &a[a.len() - 1]);
                if dst.starts_with("prod-web:") {
                    let content = std::fs::read_to_string(src).unwrap_or_default();
                    up.lock().unwrap().push((dst.clone(), content));
                    return up_result.clone();
                }
                let name = src.rsplit('/').next().unwrap().trim_matches('\'');
                let name = name.replace("'\\''", "'");
                std::fs::write(std::path::Path::new(dst).join(name), body).unwrap();
                return ok("");
            }
            let c = crate::testutil::remote_cmd(a).unwrap_or("");
            if let Some(rest) = c.strip_prefix("p=") {
                let q = rest.split_once("; n=0\n").unwrap().0;
                return ok(&format!(
                    "{}\0",
                    phys.map_or_else(|| unquote(q), String::from)
                ));
            }
            if c.starts_with("f=") {
                return ok(std::str::from_utf8(STAMP).unwrap());
            }
            if let Some(rest) = c.split_once("t=$(mktemp ").map(|(_, r)| r) {
                let q = rest.split_once(") || exit 1").unwrap().0;
                return ok(&format!("{}\0", unquote(q).replace("XXXXXX", "Ab12Cd")));
            }
            if c.starts_with("t='") {
                return mv_result.clone();
            }
            ok("")
        });
        (f, uploads)
    }

    fn scp_fake(
        body: &'static str,
        up_result: crate::session::CmdOutput,
        mv_result: crate::session::CmdOutput,
    ) -> (Arc<FakeCmd>, Uploads) {
        scp_fake_at(body, up_result, mv_result, None)
    }

    #[test]
    fn fetch_downloads_into_a_private_temp_dir_and_stamps_it() {
        let (f, _) = scp_fake("orig\n", ok(""), ok(""));
        let s = session(Arc::clone(&f));
        let copy = fetch(&s, &p("/srv/it's a.txt"), true).unwrap();
        assert_eq!(copy.local, copy.dir.path().join("it's a.txt"));
        assert_eq!(std::fs::read_to_string(&copy.local).unwrap(), "orig\n");
        let mode = copy.dir.path().metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let calls = f.scp_calls();
        assert_eq!(calls.len(), 1);
        let a = &calls[0];
        assert!(a.contains(&"BatchMode=yes".to_string()));
        assert_eq!(a[a.len() - 2], "prod-web:/srv/it's a.txt");
        assert_eq!(a[a.len() - 1], copy.dir.path().to_string_lossy());
        assert!(!copy.stamp.as_ref().unwrap().differs(&copy.local).unwrap());
    }

    #[test]
    fn fetch_in_legacy_scp_mode_quotes_the_remote_path() {
        let (f, _) = scp_fake("x", ok(""), ok(""));
        let s = session_mode(Arc::clone(&f), ScpMode::Legacy);
        fetch(&s, &p("/srv/it's a.txt"), true).unwrap();
        let a = &f.scp_calls()[0];
        assert_eq!(a[a.len() - 2], "prod-web:'/srv/it'\\''s a.txt'");
    }

    #[test]
    fn fetch_failures_are_errors() {
        let f = FakeCmd::new(|_| fail(1, "scp: /srv/x: No such file or directory\n"));
        let e = fetch(&session(f), &p("/srv/x"), true).unwrap_err();
        assert!(e.contains("No such file"), "{e}");
        // stamped, scp "succeeds" but nothing arrived
        let f = FakeCmd::new(|a| {
            let stamp = crate::testutil::remote_cmd(a).is_some_and(|c| c.starts_with("f="));
            ok(if stamp { "1 2 3 4 3" } else { "" })
        });
        let e = fetch(&session(Arc::clone(&f)), &p("/srv/x"), true).unwrap_err();
        assert!(e.contains("내려받은 파일을 읽을 수 없음"), "{e}");
        assert_eq!(f.scp_calls().len(), 1);
        let f = FakeCmd::new(|_| code(255));
        let s = session(f);
        assert_eq!(
            fetch(&s, &p("/srv/x"), true).unwrap_err(),
            crate::session::disconnected_msg()
        );
        assert!(!s.is_alive());
    }

    #[test]
    fn fetch_stamps_the_remote_file_before_downloading_it() {
        let (f, _) = scp_fake("orig", ok(""), ok(""));
        let copy = fetch(&session(Arc::clone(&f)), &p("/srv/a"), true).unwrap();
        assert_eq!(copy.remote, STAMP);
        let log = f.log.lock().unwrap().clone();
        let stamp_at = log
            .iter()
            .position(|a| crate::testutil::remote_cmd(a).is_some_and(|c| c.starts_with("f=")))
            .unwrap();
        assert!(stamp_at < log.iter().position(|a| a[0] == "scp").unwrap());
        // no stamp, no download
        for answer in [fail(1, "stat: cannot stat\n"), ok("")] {
            let f = FakeCmd::new(move |_| answer.clone());
            assert!(fetch(&session(Arc::clone(&f)), &p("/srv/a"), true).is_err());
            assert!(f.scp_calls().is_empty());
        }
    }

    #[test]
    fn stamp_ignores_rewrites_of_identical_bytes() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, "abc").unwrap();
        let st = FileStamp::of(&f).unwrap();
        assert!(!st.differs(&f).unwrap());
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(&f, "abc").unwrap(); // newer mtime, same content
        assert!(!st.differs(&f).unwrap(), "touched but unchanged");
        std::fs::write(&f, "abd").unwrap(); // same length, other bytes
        assert!(st.differs(&f).unwrap());
        std::fs::write(&f, "abc").unwrap();
        assert!(!st.differs(&f).unwrap());
        std::fs::write(&f, "abcd").unwrap();
        assert!(st.differs(&f).unwrap());
        std::fs::remove_file(&f).unwrap();
        assert!(st.differs(&f).is_err());
    }

    #[test]
    fn stamp_sees_same_length_changes_even_when_the_mtime_is_restored() {
        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f");
        std::fs::write(&f, "abc").unwrap();
        let old = std::fs::metadata(&f).unwrap().modified().unwrap();
        let st = FileStamp::of(&f).unwrap();
        std::fs::write(&f, "xyz").unwrap(); // same length, other bytes
        std::fs::File::options()
            .write(true)
            .open(&f)
            .unwrap()
            .set_modified(old)
            .unwrap(); // ... and the old mtime put back
        assert_eq!(std::fs::metadata(&f).unwrap().modified().unwrap(), old);
        assert!(st.differs(&f).unwrap(), "content decides, not size+mtime");
    }

    #[test]
    fn upload_resolves_creates_an_exclusive_temp_then_scps_onto_it_and_replaces() {
        let (f, ups) = scp_fake("", ok(""), ok(""));
        let s = session(Arc::clone(&f));
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("a b.txt");
        std::fs::write(&local, "new content").unwrap();
        upload_replace(&s, &local, &p("/srv/it's/a b.txt"), STAMP).unwrap();
        let ups = ups.lock().unwrap().clone();
        assert_eq!(
            ups,
            vec![(
                "prod-web:/srv/it's/.hdir-edit.Ab12Cd".to_string(),
                "new content".to_string()
            )],
            "scp goes onto the exact path mktemp returned"
        );
        use crate::remote::{mktemp_cmd, replace_cmd, resolve_cmd};
        let u = |v: Vec<u8>| String::from_utf8(v).unwrap();
        assert_eq!(
            f.remote_cmds(),
            vec![
                u(resolve_cmd(b"/srv/it's/a b.txt")),
                u(mktemp_cmd(&crate::remote::RemoteOs::Linux, b"/srv/it's")),
                u(replace_cmd(
                    &crate::remote::RemoteOs::Linux,
                    b"/srv/it's/.hdir-edit.Ab12Cd",
                    b"/srv/it's/a b.txt",
                    11,
                    STAMP,
                )),
            ]
        );
    }

    #[test]
    fn upload_through_a_symlink_puts_the_temp_next_to_the_real_file_and_replaces_that() {
        let (f, ups) = scp_fake_at("", ok(""), ok(""), Some("/data/real/target.txt"));
        let s = session(Arc::clone(&f));
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("l");
        std::fs::write(&local, "abc").unwrap();
        upload_replace(&s, &local, &p("/srv/link"), STAMP).unwrap();
        assert_eq!(
            ups.lock().unwrap()[0].0,
            "prod-web:/data/real/.hdir-edit.Ab12Cd"
        );
        let cmds = f.remote_cmds();
        assert!(
            cmds[1].contains("'/data/real/.hdir-edit.XXXXXX'"),
            "{}",
            cmds[1]
        );
        assert!(
            cmds[2].starts_with("t='/data/real/.hdir-edit.Ab12Cd'; o='/data/real/target.txt'"),
            "{}",
            cmds[2]
        );
        assert!(
            cmds.iter()
                .all(|c| !c.contains("cat --") || c.contains("-gt 1"))
        );
    }

    #[test]
    fn upload_into_the_root_directory_uses_a_root_template() {
        let (f, _) = scp_fake_at("", ok(""), ok(""), Some("/top.txt"));
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("l");
        std::fs::write(&local, "abc").unwrap();
        upload_replace(&session(Arc::clone(&f)), &local, &p("/top.txt"), STAMP).unwrap();
        assert!(f.remote_cmds()[1].contains("'/.hdir-edit.XXXXXX'"));
    }

    #[test]
    fn upload_failures_clean_up_the_remote_temp_file_and_never_touch_the_original() {
        let rm = "rm -f -- '/srv/.hdir-edit.Ab12Cd'";
        let (f, _) = scp_fake(
            "",
            fail(1, "scp: write failed: No space left on device\n"),
            ok(""),
        );
        let s = session(Arc::clone(&f));
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("a");
        std::fs::write(&local, "x").unwrap();
        let e = upload_replace(&s, &local, &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("No space left"), "{e}");
        let cmds = f.remote_cmds();
        assert_eq!(cmds.len(), 3, "resolve, mktemp, cleanup: no replace");
        assert_eq!(cmds[2], rm);

        let (f, _) = scp_fake("", ok(""), fail(1, "mv: cannot move: Permission denied\n"));
        let e = upload_replace(&session(Arc::clone(&f)), &local, &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("Permission denied"), "{e}");
        let cmds = f.remote_cmds();
        assert_eq!(cmds.len(), 4);
        assert_eq!(cmds[3], rm);

        // size mismatch after the upload
        let (f, _) = scp_fake("", ok(""), code(crate::remote::REPLACE_SIZE));
        let e = upload_replace(&session(Arc::clone(&f)), &local, &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("크기"), "{e}");
        assert_eq!(f.remote_cmds()[3], rm);
    }

    #[test]
    fn upload_stops_before_scp_when_resolve_or_mktemp_fails() {
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("a");
        std::fs::write(&local, "x").unwrap();
        for (starts, err) in [
            ("p=", "not a regular file"),
            ("me=$(id -u)", "Permission denied"),
        ] {
            let f = FakeCmd::new(move |a| {
                if crate::testutil::remote_cmd(a).is_some_and(|c| c.starts_with(starts)) {
                    fail(1, &format!("{err}\n"))
                } else if crate::testutil::remote_cmd(a).is_some_and(|c| c.starts_with("p=")) {
                    ok("/srv/a\0")
                } else {
                    ok("")
                }
            });
            let e =
                upload_replace(&session(Arc::clone(&f)), &local, &p("/srv/a"), STAMP).unwrap_err();
            assert!(e.contains(err), "{e}");
            assert!(f.scp_calls().is_empty(), "{starts}");
            assert!(f.remote_cmds().iter().all(|c| !c.starts_with("rm ")));
        }
        // garbage answers are refused too
        let f = FakeCmd::new(|_| ok("relative\0"));
        assert!(upload_replace(&session(f), &local, &p("/srv/a"), STAMP).is_err());
    }

    #[test]
    fn upload_to_a_file_of_another_owner_replaces_nothing_and_keeps_the_temp() {
        let (f, _) = scp_fake("", ok(""), code(crate::remote::REPLACE_NOT_OWNER));
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("a");
        std::fs::write(&local, "x").unwrap();
        let e = upload_replace(&session(Arc::clone(&f)), &local, &p("/srv/a"), STAMP).unwrap_err();
        assert!(
            e.contains("소유자") && e.contains("/srv/.hdir-edit.Ab12Cd"),
            "{e}"
        );
        assert_eq!(
            f.remote_cmds().len(),
            3,
            "no rm of the kept temp: {:?}",
            f.remote_cmds()
        );
    }

    // The real scripts, run by a local sh on real files.

    /// Upload over a remote file that did not change since now.
    fn upload_fresh(s: &RemoteSession, local: &Path, remote: &Path) -> Result<(), String> {
        let st = remote_stamp(s, remote).unwrap_or_default();
        upload_replace(s, local, remote, &st)
    }

    fn mode_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    fn edited(t: &Path, content: &str) -> PathBuf {
        let l = t.join("edited-local");
        std::fs::write(&l, content).unwrap();
        l
    }

    fn no_temp_left(dir: &Path) {
        let left: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .filter(|n| n.to_string_lossy().starts_with(".hdir-edit"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn real_upload_preserves_the_mode_of_the_original() {
        for mode in [0o640, 0o600, 0o755, 0o444] {
            let t = tempfile::tempdir().unwrap();
            let dir = std::fs::canonicalize(t.path()).unwrap();
            let target = dir.join("it's a file.txt");
            std::fs::write(&target, "old").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(mode)).unwrap();
            let local = edited(&dir, "brand new");
            let s = local_session(&dir);
            upload_fresh(&s, &local, &target).unwrap();
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "brand new");
            assert_eq!(mode_of(&target), mode, "{mode:o}");
            no_temp_left(&dir);
        }
    }

    #[test]
    fn real_upload_refuses_a_directory_others_can_write_without_sticky() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let open = root.join("open");
        std::fs::create_dir(&open).unwrap();
        let target = open.join("f.txt");
        std::fs::write(&target, "old").unwrap();
        // the link lives in a safe dir; the real file's dir decides
        symlink(&target, root.join("link")).unwrap();
        let local = edited(&root, "secret edit");
        let s = local_session(&root);
        // others could swap the temp (g+w: see the mktemp group tests)
        for mode in [0o777, 0o773, 0o707, 0o2777] {
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(mode)).unwrap();
            for remote in [target.clone(), root.join("link")] {
                let e = upload_fresh(&s, &local, &remote).unwrap_err();
                assert!(e.contains("다른 사용자가 쓸 수 있는"), "{mode:o}: {e}");
                assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
                no_temp_left(&open);
            }
        }
        assert!(local.exists(), "the edited copy stays local");
    }

    #[test]
    fn real_upload_works_in_private_and_sticky_directories() {
        for mode in [0o700, 0o755, 0o1777, 0o1733, 0o1770] {
            let t = tempfile::tempdir().unwrap();
            let root = std::fs::canonicalize(t.path()).unwrap();
            let d = root.join("d");
            std::fs::create_dir(&d).unwrap();
            let target = d.join("f.txt");
            std::fs::write(&target, "old").unwrap();
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
            let local = edited(&root, "new");
            upload_fresh(&local_session(&root), &local, &target)
                .unwrap_or_else(|e| panic!("{mode:o}: {e}"));
            assert_eq!(std::fs::read_to_string(&target).unwrap(), "new", "{mode:o}");
            no_temp_left(&d);
        }
    }

    /// Runs the real `mktemp_cmd` on dir `d` (mode `mode`) with fake tools
    /// first on PATH; returns the exit code and whether a temp was made.
    fn mktemp_with(mode: u32, fakes: &[(&str, &str)]) -> (Option<i32>, bool) {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        // a private parent whatever the umask (002 makes it group-writable)
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let d = root.join("d");
        std::fs::create_dir(&d).unwrap();
        let gid = std::os::unix::fs::MetadataExt::gid(&std::fs::metadata(&d).unwrap());
        for (name, body) in fakes {
            let p = bin.join(name);
            let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&d).unwrap());
            let body = body
                .replace("GID", &gid.to_string())
                .replace("UID", &uid.to_string());
            crate::testutil::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
        }
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
        let mut script = format!("PATH='{}':\"$PATH\"\n", bin.display()).into_bytes();
        script.extend(crate::remote::mktemp_cmd(
            &crate::testutil::local_os(),
            d.as_os_str().as_encoded_bytes(),
        ));
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&script))
            .output()
            .unwrap();
        let made = std::fs::read_dir(&d).unwrap().count() > 0;
        (out.status.code(), made)
    }

    /// `id` of an account with uid `uid` whose primary group (`gid`, named
    /// `gname`) is or is not its own user-private group.
    fn fake_id(uid: &str, gid: &str, gname: &str) -> String {
        format!(
            "case \"$1\" in -u) echo {uid};; -g) echo {gid};; -gn) echo {gname};; \
             -un) echo me;; *) exit 1;; esac"
        )
    }

    /// `getent` whose group `GID` has `members`, and whose passwd lists `me`
    /// plus `extra` lines.
    fn fake_getent(members: &str, extra: &str) -> String {
        format!(
            "case \"$1\" in group) echo \"me:x:GID:{members}\";; \
             passwd) printf 'me:x:UID:GID::/:/bin/sh\\n{extra}';; *) exit 2;; esac"
        )
    }

    #[test]
    fn a_failing_permission_check_stops_before_mktemp() {
        assert_eq!(mktemp_with(0o700, &[("find", "exit 1")]), (Some(1), false));
        assert_eq!(mktemp_with(0o700, &[("id", "exit 1")]), (Some(1), false));
        let id = fake_id("UID", "GID", "me");
        let get = fake_getent("", "");
        let stat = [("id", id.as_str()), ("getent", &get), ("stat", "exit 1")];
        assert_eq!(
            mktemp_with(0o770, &stat),
            (Some(UNSAFE_DIR), false),
            "gid unknown"
        );
        // names that cannot be looked up are never "equal"
        let blank = "case \"$1\" in -u) echo UID;; -g) echo GID;; *) exit 1;; esac";
        let tools = [("id", blank), ("getent", &get)];
        assert_eq!(mktemp_with(0o770, &tools), (Some(UNSAFE_DIR), false));
        let no_getent = [("id", id.as_str()), ("getent", "exit 127")];
        assert_eq!(mktemp_with(0o770, &no_getent), (Some(UNSAFE_DIR), false));
    }

    #[test]
    fn a_failing_account_list_refuses_group_writable_dirs() {
        let own = fake_id("UID", "GID", "me");
        let get = "case \"$1\" in group) echo 'me:x:GID:';; *) exit 2;; esac";
        assert_eq!(
            mktemp_with(0o775, &[("id", &own), ("getent", get)]),
            (Some(UNSAFE_DIR), false)
        );
    }

    #[test]
    fn the_permission_check_names_the_raw_directory_bytes() {
        let c = crate::remote::mktemp_cmd(&crate::remote::RemoteOs::Linux, b"/srv/bad\xff");
        let raw = b"c='/srv/bad\xff'; while :; do chk \"$c\"";
        assert!(
            c.windows(raw.len()).any(|w| w == raw),
            "raw bytes in every check"
        );
        let replacement = "\u{FFFD}".as_bytes();
        assert!(
            !c.windows(3).any(|w| w == replacement),
            "nothing decoded lossily"
        );
    }

    #[test]
    fn real_dir_count_stops_at_the_cap_even_when_find_is_cut_off() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("big");
        std::fs::create_dir(&d).unwrap();
        let count = |cap: usize| {
            let out = std::process::Command::new("sh")
                .arg("-c")
                .arg(
                    <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(
                        &crate::remote::preview_cmd_capped(
                            &crate::testutil::local_os(),
                            d.as_os_str().as_encoded_bytes(),
                            10,
                            cap,
                        ),
                    ),
                )
                .output()
                .unwrap();
            assert_eq!(
                out.status.code(),
                Some(crate::remote::PREVIEW_DIR),
                "{out:?}"
            );
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<usize>()
                .unwrap()
        };
        // 1000 names of ~100 bytes: more than a pipe buffer, so with a small
        // cap `head` quits early and find is cut off (SIGPIPE)
        let pad = "x".repeat(100);
        for i in 0..1000 {
            std::fs::File::create(d.join(format!("{pad}\n{i}"))).unwrap();
        }
        assert_eq!(count(20), 21, "one past the cap, then stop");
        assert_eq!(count(1000), 1000, "exactly the cap");
        assert_eq!(count(999), 1000);
        assert_eq!(count(5000), 1000, "under the cap: all of them");
    }

    #[test]
    fn group_writable_dirs_are_fine_only_for_an_exclusive_private_group() {
        let own = fake_id("UID", "GID", "me");
        let alone = fake_getent("", "");
        let ok_tools = [("id", own.as_str()), ("getent", &alone)];
        assert_eq!(mktemp_with(0o775, &ok_tools), (Some(0), true), "UPG");
        assert_eq!(mktemp_with(0o2770, &ok_tools), (Some(0), true), "UPG");
        let refused = |tools: &[(&str, &str)], why: &str| {
            assert_eq!(
                mktemp_with(0o775, tools),
                (Some(UNSAFE_DIR), false),
                "{why}"
            );
        };
        let shared = fake_id("UID", "GID", "staff");
        refused(
            &[("id", &shared), ("getent", &alone)],
            "group named otherwise",
        );
        let other = fake_id("UID", "999999", "me");
        refused(
            &[("id", &other), ("getent", &alone)],
            "not my primary group",
        );
        let member = fake_getent("bob", "");
        refused(&[("id", &own), ("getent", &member)], "bob is a member");
        let primary = fake_getent("", "bob:x:1234:GID::/:/bin/sh\\n");
        refused(&[("id", &own), ("getent", &primary)], "bob's primary group");
        // others can write: refused whatever the group
        assert_eq!(mktemp_with(0o777, &ok_tools), (Some(UNSAFE_DIR), false));
    }

    #[test]
    fn dirs_owned_by_someone_else_are_refused_even_when_private() {
        if unsafe { libc::getuid() } == 0 {
            return; // root owns everything here and is trusted
        }
        let stranger = fake_id("999999", "GID", "staff");
        assert_eq!(
            mktemp_with(0o700, &[("id", &stranger)]),
            (Some(UNSAFE_DIR), false)
        );
    }

    /// `ls` answering `-ld` (Linux) and `-lde` (macOS) for any path.
    fn fake_ls(linux_mode: &str, mac_acl: &str) -> String {
        format!(
            "case \"$1\" in -ld) printf '%s 2 me me 64 Jan 1 %s\\n' '{linux_mode}' \"$3\";; \
             -lde) printf 'drwxr-xr-x+ 2 me me 64 Jan 1 %s\\n{mac_acl}' \"$3\";; *) exit 2;; esac"
        )
    }

    #[test]
    fn dirs_with_an_acl_that_may_grant_writes_are_refused() {
        let grants = fake_ls("drwxr-xr-x+", " 0: user:bob allow add_file,delete_child\\n");
        assert_eq!(
            mktemp_with(0o700, &[("ls", &grants)]),
            (Some(UNSAFE_DIR), false)
        );
        // a deny-only ACL (macOS homes) or an SELinux context ('.') is fine
        let harmless = fake_ls("drwxr-xr-x.", " 0: group:everyone deny delete\\n");
        assert_eq!(mktemp_with(0o700, &[("ls", &harmless)]), (Some(0), true));
        assert_eq!(mktemp_with(0o700, &[("ls", "exit 1")]), (Some(1), false));
        // the macOS parse must not turn a failing grep into "no ACL"
        if cfg!(target_os = "macos") {
            let tools = [("ls", grants.as_str()), ("grep", "exit 2")];
            assert_eq!(mktemp_with(0o700, &tools), (Some(1), false));
            let tools = [("ls", grants.as_str()), ("sed", "exit 2")];
            assert_eq!(mktemp_with(0o700, &tools), (Some(1), false));
        }
    }

    #[test]
    fn real_upload_refuses_when_a_parent_directory_can_be_swapped() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let s = local_session(&root);
        for (mode, safe) in [(0o777, false), (0o1777, true), (0o755, true)] {
            let up = root.join(format!("up{mode:o}"));
            let inner = up.join("inner");
            std::fs::create_dir_all(&inner).unwrap();
            let target = inner.join("f");
            std::fs::write(&target, "old").unwrap();
            std::fs::set_permissions(&up, std::fs::Permissions::from_mode(mode)).unwrap();
            let local = edited(&root, "new");
            let got = upload_fresh(&s, &local, &target);
            if safe {
                got.unwrap_or_else(|e| panic!("{mode:o}: {e}"));
                assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
            } else {
                let e = got.unwrap_err();
                assert!(e.contains("다른 사용자가 쓸 수 있는"), "{e}");
                assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
            }
            no_temp_left(&inner);
        }
    }

    #[test]
    fn a_count_cut_off_by_sigpipe_is_still_a_count() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        // an endless listing: only SIGPIPE from `head` stops it
        crate::testutil::write_script(
            &bin.join("find"),
            "#!/bin/sh\nwhile :; do printf 'x\\0'; done\n",
        );
        let d = root.join("d");
        std::fs::create_dir(&d).unwrap();
        let mut script = format!("PATH='{}':\"$PATH\"\n", bin.display()).into_bytes();
        script.extend(crate::remote::preview_cmd_capped(
            &crate::testutil::local_os(),
            d.as_os_str().as_encoded_bytes(),
            10,
            20,
        ));
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&script))
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(crate::remote::PREVIEW_DIR),
            "{out:?}"
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "21");
    }

    #[test]
    fn sticky_dirs_are_fine_only_when_owned_by_the_user_or_root() {
        let me = fake_id("UID", "GID", "staff");
        assert_eq!(mktemp_with(0o1777, &[("id", &me)]), (Some(0), true));
        assert_eq!(mktemp_with(0o1770, &[("id", &me)]), (Some(0), true));
        // owned by someone else (as far as `id -u` says): they could swap it
        // (root owns the test dir when run as root, and root is trusted)
        if unsafe { libc::getuid() } == 0 {
            return;
        }
        let stranger = fake_id("999999", "GID", "staff");
        assert_eq!(
            mktemp_with(0o1777, &[("id", &stranger)]),
            (Some(UNSAFE_DIR), false)
        );
    }

    #[test]
    fn real_dir_preview_reports_a_failing_listing() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let d = root.join("d");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("f"), "x").unwrap();
        let bin = root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        crate::testutil::write_script(&bin.join("find"), "#!/bin/sh\nexit 1\n");
        let mut script = format!("PATH='{}':\"$PATH\"\n", bin.display()).into_bytes();
        script.extend(crate::remote::preview_cmd(
            &crate::testutil::local_os(),
            d.as_os_str().as_encoded_bytes(),
            10,
        ));
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&script))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&out.stderr).contains("cannot list"));
    }

    #[test]
    fn real_dir_preview_counts_names_that_are_not_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        std::fs::create_dir(&d).unwrap();
        std::fs::write(d.join("ok"), "x").unwrap();
        // APFS refuses invalid UTF-8 names; skip the bad one there
        let bad = d.join(std::ffi::OsStr::from_bytes(b"bad\xff\xfe"));
        let n = if std::fs::write(&bad, "x").is_ok() {
            2
        } else {
            1
        };
        let s = crate::testutil::local_session(t.path());
        assert_eq!(
            preview(&s, &d, Limits::PREVIEW),
            Preview::Info(format!("원격 디렉터리 · 항목 {n}개"))
        );
    }

    #[test]
    fn unsafe_directory_refusal_happens_before_any_temp_or_scp() {
        let t = tempfile::tempdir().unwrap();
        let local = t.path().join("a");
        std::fs::write(&local, "x").unwrap();
        let f = FakeCmd::new(|a| match crate::testutil::remote_cmd(a) {
            Some(c) if c.starts_with("p=") => ok("/srv/a\0"),
            Some(c) if c.contains("mktemp") => code(crate::remote::UNSAFE_DIR),
            _ => ok(""),
        });
        let e = upload_replace(&session(Arc::clone(&f)), &local, &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("다른 사용자가 쓸 수 있는 디렉터리"), "{e}");
        assert!(f.scp_calls().is_empty());
        assert!(f.remote_cmds().iter().all(|c| !c.starts_with("rm ")));
    }

    #[test]
    fn real_upload_through_symlinks_keeps_the_links_and_writes_the_target() {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::fs::create_dir_all(root.join("links")).unwrap();
        let target = root.join("real/target.txt");
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        // links/l2 -> l1 (relative) -> ../real/target.txt (relative)
        symlink("../real/target.txt", root.join("links/l1")).unwrap();
        symlink("l1", root.join("links/l2")).unwrap();
        let local = edited(&root, "through the link");
        let s = local_session(&root);
        upload_fresh(&s, &local, &root.join("links/l2")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "through the link"
        );
        for l in ["links/l1", "links/l2"] {
            assert!(
                std::fs::symlink_metadata(root.join(l))
                    .unwrap()
                    .is_symlink(),
                "{l}"
            );
        }
        assert_eq!(
            std::fs::read_link(root.join("links/l1")).unwrap(),
            Path::new("../real/target.txt")
        );
        assert_eq!(mode_of(&target), 0o640);
        no_temp_left(&root.join("real"));
        no_temp_left(&root.join("links"));
        // a dangling link is an error, nothing is created
        symlink("gone", root.join("links/dangling")).unwrap();
        assert!(upload_fresh(&s, &local, &root.join("links/dangling")).is_err());
        assert!(!root.join("links/gone").exists());
        no_temp_left(&root.join("links"));
    }

    #[test]
    fn real_upload_keeps_the_inode_of_a_hard_linked_file() {
        use std::os::unix::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(t.path()).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "shared").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        let ino = std::fs::metadata(&a).unwrap().ino();
        let local = edited(&dir, "edited shared");
        upload_fresh(&local_session(&dir), &local, &a).unwrap();
        assert_eq!(std::fs::metadata(&a).unwrap().nlink(), 2, "link count kept");
        assert_eq!(std::fs::metadata(&a).unwrap().ino(), ino);
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "edited shared");
        no_temp_left(&dir);
        assert!(backups(&dir).is_empty(), "backup removed after success");
    }

    #[test]
    fn real_upload_into_a_directory_ending_in_newline_writes_only_that_file() {
        let (_t, work) = newline_twins();
        let local = edited(work.parent().unwrap(), "edited");
        let s = local_session(&work);
        upload_fresh(&s, &local, &work.join("a\n/f")).unwrap();
        assert_eq!(
            std::fs::read_to_string(work.join("a\n/f")).unwrap(),
            "edited"
        );
        assert_eq!(std::fs::read_to_string(work.join("a/f")).unwrap(), "keep");
        no_temp_left(&work.join("a"));
        no_temp_left(&work.join("a\n"));
    }

    #[test]
    fn real_edit_refuses_to_replace_a_file_changed_on_the_remote_meanwhile() {
        let t = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(t.path()).unwrap();
        let target = dir.join("it's.txt");
        std::fs::write(&target, "v1").unwrap();
        let s = local_session(&dir);
        let copy = fetch(&s, &target, true).unwrap();
        assert_eq!(std::fs::read_to_string(&copy.local).unwrap(), "v1");
        // someone else saves the remote file while we edit
        std::fs::write(&target, "v2").unwrap();
        std::fs::write(&copy.local, "mine").unwrap();
        let e = upload_replace(&s, &copy.local, &target, &copy.remote).unwrap_err();
        assert!(e.contains("원격 파일이 바뀌어"), "{e}");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "v2",
            "theirs kept"
        );
        assert_eq!(std::fs::read_to_string(&copy.local).unwrap(), "mine");
        no_temp_left(&dir);
    }

    #[test]
    fn real_edit_sees_a_same_size_change_with_the_mtime_restored() {
        let t = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(t.path()).unwrap();
        let target = dir.join("f");
        std::fs::write(&target, "aaaa").unwrap();
        let s = local_session(&dir);
        let before = remote_stamp(&s, &target).unwrap();
        let mtime = std::fs::metadata(&target).unwrap().modified().unwrap();
        std::fs::write(&target, "bbbb").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
        assert_ne!(remote_stamp(&s, &target).unwrap(), before);
        // a hard-linked file is checked too, before its backup is made
        std::fs::hard_link(&target, dir.join("g")).unwrap();
        let stale = remote_stamp(&s, &target).unwrap();
        std::fs::write(&target, "cccc").unwrap();
        let local = edited(&dir, "mine");
        assert!(upload_replace(&s, &local, &target, &stale).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("g")).unwrap(), "cccc");
        assert!(backups(&dir).is_empty());
        no_temp_left(&dir);
    }

    #[test]
    fn real_edit_of_an_unchanged_remote_file_through_a_symlink_replaces_it() {
        let t = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(t.path()).unwrap();
        std::fs::write(dir.join("real"), "v1").unwrap();
        symlink("real", dir.join("link")).unwrap();
        let s = local_session(&dir);
        let copy = fetch(&s, &dir.join("link"), true).unwrap();
        std::fs::write(&copy.local, "mine").unwrap();
        upload_replace(&s, &copy.local, &dir.join("link"), &copy.remote).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("real")).unwrap(), "mine");
    }

    #[test]
    fn real_replace_rechecks_a_hard_linked_file_after_backing_it_up() {
        // someone saves the original while its backup is being copied
        let (_t, dir, cmd) = hard_linked_with_fakes(&[(
            "cp",
            "/bin/cp \"$@\" || exit 1; printf other > \"$(dirname \"$0\")/../d/a\"",
        )]);
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_CHANGED));
        assert_eq!(std::fs::read_to_string(dir.join("b")).unwrap(), "other");
        assert!(backups(&dir).is_empty(), "backup removed");
    }

    #[test]
    fn real_replace_rechecks_right_before_the_mv() {
        // someone saves the original while the temp gets its group
        let (_t, dir, cmd) = replace_with_fakes(
            &[
                ("stat", STAT_OTHER_GID),
                ("chgrp", "printf other > \"$(dirname \"$0\")/../d/a\""),
            ],
            false,
        );
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_CHANGED));
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "other");
    }

    #[test]
    fn real_replace_refuses_a_change_made_while_the_checksum_runs() {
        // cksum reads the old content, then the file grows behind it
        let (_t, dir, cmd) = replace_with_fakes(
            &[(
                "cksum",
                "/usr/bin/cksum \"$@\"; r=$?; printf more >> \"$(dirname \"$0\")/../d/a\"; exit $r",
            )],
            false,
        );
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_CHANGED));
        assert_eq!(
            std::fs::read_to_string(dir.join("a")).unwrap(),
            "sharedmore"
        );
    }

    #[test]
    fn real_replace_refuses_a_same_length_rewrite_with_the_mtime_restored() {
        // during the checksum: same-length rewrite, mtime put back (ctime
        // cannot be put back), all within the same second
        let (_t, dir, cmd) = replace_with_fakes(
            &[(
                "cksum",
                "/usr/bin/cksum \"$@\"; r=$?; d=\"$(dirname \"$0\")\"; \
                 touch -r \"$d/../d/a\" \"$d/ref\"; printf SHARED > \"$d/../d/a\"; \
                 touch -r \"$d/ref\" \"$d/../d/a\"; exit $r",
            )],
            false,
        );
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_CHANGED));
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "SHARED");
    }

    #[test]
    fn real_replace_refuses_when_the_mode_was_tightened_meanwhile() {
        let (_t, dir, _) = replace_with_fakes(&[], false);
        std::fs::set_permissions(dir.join("a"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let s = local_session(&dir);
        let stale = remote_stamp(&s, &dir.join("a")).unwrap();
        std::fs::set_permissions(dir.join("a"), std::fs::Permissions::from_mode(0o600)).unwrap();
        let local = edited(dir.parent().unwrap(), "mine");
        let e = upload_replace(&s, &local, &dir.join("a"), &stale).unwrap_err();
        assert!(e.contains("원격 파일이 바뀌어"), "{e}");
        assert_eq!(mode_of(&dir.join("a")), 0o600);
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "shared");
    }

    #[test]
    fn real_replace_of_a_changed_file_skips_the_checksum() {
        let (_t, dir, cmd) = replace_with_fakes(
            &[("cksum", ": > \"$(dirname \"$0\")/cksum-called\"; exit 1")],
            false,
        );
        std::fs::write(dir.join("a"), "changed!").unwrap();
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_CHANGED));
        assert!(!dir.parent().unwrap().join("bin/cksum-called").exists());
    }

    #[test]
    fn real_replace_of_a_changed_hard_linked_file_makes_no_backup() {
        // a fake cp records any backup attempt
        let (_t, dir, cmd) = hard_linked_with_fakes(&[(
            "cp",
            ": > \"$(dirname \"$0\")/cp-called\"; exec /bin/cp \"$@\"",
        )]);
        std::fs::write(dir.join("a"), "changed!").unwrap();
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_CHANGED));
        assert!(!dir.parent().unwrap().join("bin/cp-called").exists());
        assert!(backups(&dir).is_empty());
    }

    /// Fake `stat` reporting group 999999 for `stat -c|-f %g`, so the group
    /// branch runs whatever groups the account has.
    const STAT_OTHER_GID: &str =
        "if [ \"$2\" = %g ]; then echo 999999; else exec /usr/bin/stat \"$@\"; fi";

    #[test]
    fn replace_script_group_branch_without_a_second_group() {
        let (_t, dir, cmd) =
            replace_with_fakes(&[("stat", STAT_OTHER_GID), ("chgrp", "exit 1")], false);
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_GROUP));
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "shared");

        let rec = "echo \"$@\" > \"$(dirname \"$0\")/chgrp-args\"";
        let (_t, dir, cmd) = replace_with_fakes(&[("stat", STAT_OTHER_GID), ("chgrp", rec)], false);
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(
            out.code,
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let args = std::fs::read_to_string(dir.parent().unwrap().join("bin/chgrp-args")).unwrap();
        use std::os::unix::fs::MetadataExt;
        let gid = std::fs::metadata(&dir).unwrap().gid();
        assert_eq!(
            args.trim(),
            format!("{gid} {}", dir.join(".hdir-edit.Hl1").display()),
            "chgrp to the original's group"
        );
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "edited!");
    }

    #[test]
    fn real_stamp_refuses_a_fifo_without_reading_it() {
        let t = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(t.path()).unwrap();
        let st = std::process::Command::new("mkfifo")
            .arg(dir.join("pipe"))
            .status()
            .unwrap();
        assert!(st.success());
        symlink("pipe", dir.join("to-pipe")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let d2 = dir.clone();
        std::thread::spawn(move || {
            let s = local_session(&d2);
            let r = ["pipe", "to-pipe"].map(|n| remote_stamp(&s, &d2.join(n)).is_err());
            let _ = tx.send(r);
        });
        let r = rx
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap_or_else(|_| {
                // let blocked readers go (non-blocking: never hangs here)
                use std::os::unix::fs::OpenOptionsExt;
                for _ in 0..50 {
                    let _ = std::fs::OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(dir.join("pipe"));
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                panic!("stamping a FIFO must not block")
            });
        assert_eq!(r, [true, true]);
    }

    #[test]
    fn fetch_for_opening_only_skips_the_stamp() {
        let (f, _) = scp_fake("orig", ok(""), ok(""));
        let copy = fetch(&session(Arc::clone(&f)), &p("/srv/a"), false).unwrap();
        assert!(copy.remote.is_empty());
        assert!(copy.stamp.is_none(), "a copy only opened is never hashed");
        assert_eq!(std::fs::read(&copy.local).unwrap(), b"orig");
        assert!(!f.remote_cmds().iter().any(|c| c.starts_with("f=")));
    }

    #[test]
    fn whole_file_reads_run_without_the_short_command_timeout() {
        let (f, _) = scp_fake("orig", ok(""), ok(""));
        let s = session(Arc::clone(&f));
        let copy = fetch(&s, &p("/srv/a"), true).unwrap();
        std::fs::write(&copy.local, "mine").unwrap();
        upload_replace(&s, &copy.local, &p("/srv/a"), &copy.remote).unwrap();
        let long = f.long_cmds();
        assert!(long.iter().any(|c| c.starts_with("f=")), "stamp: {long:?}");
        assert!(
            long.iter().any(|c| c.starts_with("t='")),
            "replace: {long:?}"
        );
        assert!(
            !long
                .iter()
                .any(|c| c.starts_with("p=") || c.contains("t=$(mktemp")),
            "quick commands keep the short timeout: {long:?}"
        );
    }

    #[test]
    fn real_replace_keeps_the_temp_private_until_the_check_passes() {
        // the fake cksum records the temp's mode while the check runs
        let (_t, dir, cmd) = replace_with_fakes_prep(
            &[(
                "cksum",
                "ls -l \"$(dirname \"$0\")/../d/.hdir-edit.Hl1\" > \"$(dirname \"$0\")/seen\"; exec /usr/bin/cksum \"$@\"",
            )],
            false,
            |d| {
                let mode = |m| std::fs::Permissions::from_mode(m);
                std::fs::set_permissions(d.join("a"), mode(0o644)).unwrap();
                std::fs::set_permissions(d.join(".hdir-edit.Hl1"), mode(0o600)).unwrap();
            },
        );
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(
            out.code,
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let seen = std::fs::read_to_string(dir.parent().unwrap().join("bin/seen")).unwrap();
        assert!(
            seen.starts_with("-rw-------"),
            "temp during the check: {seen}"
        );
        assert_eq!(mode_of(&dir.join("a")), 0o644, "mode applied afterwards");
    }

    #[test]
    fn upload_reports_a_concurrent_remote_change() {
        let (f, _) = scp_fake("", ok(""), code(crate::remote::REPLACE_CHANGED));
        let s = session(Arc::clone(&f));
        let t = tempfile::tempdir().unwrap();
        let e = upload_replace(&s, &edited(t.path(), "x"), &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("원격 파일이 바뀌어"), "{e}");
        assert!(
            f.remote_cmds().last().unwrap().starts_with("rm -f -- "),
            "temp removed"
        );
    }

    #[test]
    fn real_replace_script_refuses_a_temp_of_the_wrong_size() {
        let t = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(t.path()).unwrap();
        let target = dir.join("f");
        std::fs::write(&target, "old").unwrap();
        let inner = local_session(&dir);
        // run the replace script directly with a wrong size
        let tmp = dir.join(".hdir-edit.Zz9");
        std::fs::write(&tmp, "four").unwrap();
        let cmd = crate::remote::replace_cmd(
            &inner.os,
            tmp.as_os_str().as_encoded_bytes(),
            target.as_os_str().as_encoded_bytes(),
            5,
            b"",
        );
        let out = inner.exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_SIZE));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
    }

    /// `dir/a` hard-linked as `dir/b` ("shared"), a verified temp holding
    /// "edited!", and a `bin` dir of fake tools put first on PATH.
    fn hard_linked_with_fakes(fakes: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        replace_with_fakes(fakes, true)
    }

    /// Like [`hard_linked_with_fakes`], `dir/b` only when `link`.
    fn replace_with_fakes(
        fakes: &[(&str, &str)],
        link: bool,
    ) -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        replace_with_fakes_prep(fakes, link, |_| {})
    }

    /// Like [`replace_with_fakes`]; `prep(dir)` runs before the original is
    /// stamped (changes made after the stamp count as remote changes).
    fn replace_with_fakes_prep(
        fakes: &[(&str, &str)],
        link: bool,
        prep: impl FnOnce(&Path),
    ) -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        let t = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(t.path()).unwrap();
        let dir = root.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a"), "shared").unwrap();
        if link {
            std::fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
        }
        std::fs::write(dir.join(".hdir-edit.Hl1"), "edited!").unwrap();
        prep(&dir);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for (name, body) in fakes {
            let p = bin.join(name);
            crate::testutil::write_script(&p, &format!("#!/bin/sh\n{body}\n"));
        }
        let mut cmd = format!("PATH='{}':\"$PATH\"\n", bin.display()).into_bytes();
        cmd.extend(crate::remote::replace_cmd(
            &crate::testutil::local_os(),
            dir.join(".hdir-edit.Hl1").as_os_str().as_encoded_bytes(),
            dir.join("a").as_os_str().as_encoded_bytes(),
            7,
            &remote_stamp(&local_session(&dir), &dir.join("a")).unwrap(),
        ));
        (t, dir, cmd)
    }

    fn backups(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".hdir-bak")
            })
            .collect()
    }

    #[test]
    fn real_replace_restores_a_hard_linked_file_when_the_in_place_write_fails() {
        use std::os::unix::fs::MetadataExt;
        // cat truncates the target, writes a little, then fails
        let (_t, dir, cmd) = hard_linked_with_fakes(&[("cat", "printf par; exit 1")]);
        let ino = std::fs::metadata(dir.join("a")).unwrap().ino();
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_RESTORED));
        for f in ["a", "b"] {
            assert_eq!(
                std::fs::read_to_string(dir.join(f)).unwrap(),
                "shared",
                "{f}"
            );
        }
        assert_eq!(std::fs::metadata(dir.join("a")).unwrap().ino(), ino);
        assert_eq!(std::fs::metadata(dir.join("a")).unwrap().nlink(), 2);
        assert!(backups(&dir).is_empty(), "backup removed after restoring");
    }

    #[test]
    fn real_replace_keeps_the_backup_when_restoring_fails_too() {
        // the first cp (backup) works, the second (restore) fails
        let mark = "\"$(dirname \"$0\")/used\"";
        let cp = format!("[ -e {mark} ] && exit 1; : > {mark}; exec /bin/cp \"$@\"");
        let (_t, dir, cmd) = hard_linked_with_fakes(&[("cat", "exit 1"), ("cp", &cp)]);
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_BACKUP_KEPT));
        let kept = backups(&dir);
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "shared");
        let printed = &out.stdout[..out.stdout.iter().position(|&b| b == 0).unwrap()];
        assert_eq!(printed, kept[0].as_os_str().as_encoded_bytes());
        assert_eq!(mode_of(&kept[0]) & 0o077, 0, "backup is private");
        assert!(
            dir.join(".hdir-edit.Hl1").exists(),
            "the edited temp is kept too"
        );
    }

    #[test]
    fn real_replace_touches_nothing_when_the_backup_cannot_be_made() {
        let (_t, dir, cmd) = hard_linked_with_fakes(&[("cp", "exit 1")]);
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_ne!(out.code, Some(0));
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "shared");
        assert!(backups(&dir).is_empty());
    }

    #[test]
    fn upload_reports_a_restored_or_a_kept_backup_hard_link_write() {
        let (f, _) = scp_fake("", ok(""), code(crate::remote::REPLACE_RESTORED));
        let s = session(Arc::clone(&f));
        let t = tempfile::tempdir().unwrap();
        let local = edited(t.path(), "new");
        let e = upload_replace(&s, &local, &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("원본을 복원"), "{e}");
        assert!(
            f.remote_cmds().last().unwrap().starts_with("rm -f -- "),
            "temp removed"
        );

        let mut kept = code(crate::remote::REPLACE_BACKUP_KEPT);
        kept.stdout = b"/srv/.hdir-bak.Qq1\0".to_vec();
        let (f, _) = scp_fake("", ok(""), kept);
        let s = session(Arc::clone(&f));
        let e = upload_replace(&s, &local, &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("/srv/.hdir-bak.Qq1"), "{e}");
        assert!(e.contains("/srv/.hdir-edit.Ab12Cd"), "{e}");
        assert!(
            !f.remote_cmds().iter().any(|c| c.starts_with("rm -f -- ")),
            "nothing is cleaned up"
        );
    }

    /// A group of the current user other than `not`, if any.
    fn other_group(not: u32) -> Option<u32> {
        let out = std::process::Command::new("id").arg("-G").output().ok()?;
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .filter_map(|g| g.parse().ok())
            .find(|&g| g != not)
    }

    #[test]
    fn real_upload_keeps_the_group_of_the_original() {
        use std::os::unix::fs::MetadataExt;
        let t = tempfile::tempdir().unwrap();
        let dir = std::fs::canonicalize(t.path()).unwrap();
        let target = dir.join("secret");
        std::fs::write(&target, "old").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o640)).unwrap();
        let dir_gid = std::fs::metadata(&dir).unwrap().gid();
        let Some(g) = other_group(dir_gid) else {
            eprintln!("skipped: the user belongs to a single group");
            return;
        };
        let st = std::process::Command::new("chgrp")
            .arg(g.to_string())
            .arg(&target)
            .status()
            .unwrap();
        assert!(st.success());
        let local = edited(&dir, "new secret");
        upload_fresh(&local_session(&dir), &local, &target).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new secret");
        assert_eq!(std::fs::metadata(&target).unwrap().gid(), g, "group kept");
        assert_eq!(mode_of(&target), 0o640, "mode kept after chgrp");
        no_temp_left(&dir);
    }

    #[test]
    fn real_replace_refuses_when_the_group_cannot_be_kept() {
        use std::os::unix::fs::MetadataExt;
        // the fake chgrp fails as for a group the user is not in
        let other = std::cell::Cell::new(None);
        let (_t, dir, cmd) = replace_with_fakes_prep(&[("chgrp", "exit 1")], false, |d| {
            let gid = std::fs::metadata(d.join("a")).unwrap().gid();
            if let Some(g) = other_group(gid) {
                let st = std::process::Command::new("chgrp")
                    .arg(g.to_string())
                    .arg(d.join("a"))
                    .status()
                    .unwrap();
                assert!(st.success());
                other.set(Some(g));
            }
        });
        let Some(g) = other.get() else {
            eprintln!("skipped: the user belongs to a single group");
            return;
        };
        let out = local_session(&dir).exec(&cmd).unwrap();
        assert_eq!(out.code, Some(crate::remote::REPLACE_GROUP));
        assert_eq!(std::fs::read_to_string(dir.join("a")).unwrap(), "shared");
        assert_eq!(std::fs::metadata(dir.join("a")).unwrap().gid(), g);
    }

    #[test]
    fn upload_reports_a_group_that_cannot_be_kept() {
        let (f, _) = scp_fake("", ok(""), code(crate::remote::REPLACE_GROUP));
        let s = session(Arc::clone(&f));
        let t = tempfile::tempdir().unwrap();
        let e = upload_replace(&s, &edited(t.path(), "x"), &p("/srv/a"), STAMP).unwrap_err();
        assert!(e.contains("그룹"), "{e}");
        assert!(
            f.remote_cmds().last().unwrap().starts_with("rm -f -- "),
            "temp removed"
        );
    }

    #[test]
    fn replace_script_refuses_a_file_owned_by_someone_else() {
        // Never point a test at a system file: check the script's owner guard
        // instead. A foreign-owned target can't be created without root.
        let cmd = crate::remote::replace_cmd(
            &crate::remote::RemoteOs::Linux,
            b"/tmp/x/.hdir-edit.Own1",
            b"/tmp/x/f",
            1,
            b"",
        );
        let script = String::from_utf8_lossy(&cmd);
        assert!(script.contains("!= \"$(id -u)\""), "{script}");
        assert!(
            script.contains(&format!("exit {}", crate::remote::REPLACE_NOT_OWNER)),
            "{script}"
        );
    }

    // ---- HDIR-41: cd ----

    #[test]
    fn resolve_cd_returns_the_pwd_printed_by_the_remote_shell() {
        let f = FakeCmd::new(|_| ok("/srv/data/sub\nx\0trailing"));
        let s = session(Arc::clone(&f));
        assert_eq!(
            resolve_cd(&s, &p("/srv/data"), "sub").unwrap(),
            p("/srv/data/sub\nx")
        );
        assert_eq!(
            f.remote_cmds(),
            vec!["cd -- '/srv/data' && cd -- './sub' && printf '%s\\0' \"$PWD\"".to_string()]
        );
    }

    #[test]
    fn resolve_cd_errors() {
        let f = FakeCmd::new(|_| fail(1, "sh: 1: cd: can't cd to nope\nmore\n"));
        let e = resolve_cd(&session(f), &p("/srv"), "nope").unwrap_err();
        assert_eq!(e, "sh: 1: cd: can't cd to nope");
        for out in [ok(""), ok("\0"), ok("relative\0"), ok("/no/nul")] {
            let o = out.clone();
            let f = FakeCmd::new(move |_| o.clone());
            assert!(resolve_cd(&session(f), &p("/srv"), "x").is_err());
        }
        let f = FakeCmd::new(|_| code(255));
        assert_eq!(
            resolve_cd(&session(f), &p("/srv"), "x").unwrap_err(),
            crate::session::disconnected_msg()
        );
    }

    fn goto_fake(file_reply: &'static str) -> Arc<FakeCmd> {
        FakeCmd::new(move |a| {
            let c = crate::testutil::remote_cmd(a).unwrap_or("");
            if c.contains("t=") {
                ok(file_reply)
            } else {
                fail(1, "sh: cd: x: Not a directory\nmore\n")
            }
        })
    }

    #[test]
    fn resolve_goto_on_a_folder_is_one_round_trip() {
        let f = FakeCmd::new(|_| ok("/srv/data/sub\0"));
        let g = resolve_goto(&session(Arc::clone(&f)), &p("/srv/data"), "sub", true).unwrap();
        assert_eq!(
            g,
            Goto {
                dir: p("/srv/data/sub"),
                focus: None,
                missing: false
            }
        );
        assert_eq!(f.remote_cmds().len(), 1);
    }

    #[test]
    fn resolve_goto_on_a_file_gives_its_folder_and_name() {
        let f = goto_fake("f\0/srv/data\0it's\n.txt\0");
        let g = resolve_goto(
            &session(Arc::clone(&f)),
            &p("/srv/data"),
            "it's\n.txt",
            true,
        )
        .unwrap();
        assert_eq!(
            g,
            Goto {
                dir: p("/srv/data"),
                focus: Some("it's\n.txt".into()),
                missing: false
            }
        );
        let cmds = f.remote_cmds();
        assert_eq!(cmds.len(), 2);
        assert!(
            cmds[0].ends_with("&& cd -- './it'\\''s\n.txt' && printf '%s\\0' \"$PWD\""),
            "{cmds:?}"
        );
        assert!(
            cmds[1].starts_with("cd -- '/srv/data' && { t='it'\\''s\n.txt';"),
            "{cmds:?}"
        );
    }

    #[test]
    fn resolve_goto_on_a_missing_name_is_missing_only_when_allowed() {
        let f = goto_fake("m\0/srv/data\0nope\0");
        let g = resolve_goto(&session(Arc::clone(&f)), &p("/srv/data"), "nope", true).unwrap();
        assert!(g.missing);
        assert_eq!(g.focus, Some("nope".into()));
        assert_eq!(g.dir, p("/srv/data"));
        let e = resolve_goto(&session(f), &p("/srv/data"), "nope", false).unwrap_err();
        assert_eq!(e, "sh: cd: x: Not a directory");
    }

    #[test]
    fn resolve_goto_keeps_the_folder_error_when_there_is_no_answer() {
        // no folder above it either
        let f = FakeCmd::new(|_| fail(1, "sh: cd: nope: No such file or directory\n"));
        let e = resolve_goto(&session(Arc::clone(&f)), &p("/srv"), "nope/x", true).unwrap_err();
        assert_eq!(e, "sh: cd: nope: No such file or directory");
        assert_eq!(f.remote_cmds().len(), 2);
        // a dead connection is not asked twice
        let f = FakeCmd::new(|_| code(255));
        let e = resolve_goto(&session(Arc::clone(&f)), &p("/srv"), "x", true).unwrap_err();
        assert_eq!(e, crate::session::disconnected_msg());
        assert_eq!(f.remote_cmds().len(), 1);
        // an answer that makes no sense
        for reply in ["", "f\0", "f\0relative\0x\0", "x\0/a\0b\0", "f\0/a\0\0"] {
            let f = goto_fake(reply);
            assert!(
                resolve_goto(&session(f), &p("/srv"), "x", true).is_err(),
                "{reply:?}"
            );
        }
    }

    fn forms_fake() -> Arc<FakeCmd> {
        FakeCmd::new(|a| {
            let c = crate::testutil::remote_cmd(a).unwrap_or("");
            if c.contains("{ t='x';") {
                ok("f\0/srv\0x\0")
            } else if c.contains("{ t=") {
                ok("m\0/srv\0'x'\0")
            } else {
                fail(1, "sh: cd: Not a directory\n")
            }
        })
    }

    fn forms(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn resolve_goto_any_takes_the_first_form_that_names_something() {
        let f = forms_fake();
        let g = resolve_goto_any(
            &session(Arc::clone(&f)),
            &p("/srv"),
            &forms(&["'x'", "x"]),
            true,
        )
        .unwrap();
        assert_eq!(g.focus, Some("x".into()));
        assert!(!g.missing);
        // the text as typed named a file: the others are not asked
        let f = forms_fake();
        let g = resolve_goto_any(
            &session(Arc::clone(&f)),
            &p("/srv"),
            &forms(&["x", "'x'"]),
            true,
        )
        .unwrap();
        assert_eq!(g.focus, Some("x".into()));
        assert_eq!(f.remote_cmds().len(), 2, "one folder try, one file try");
    }

    #[test]
    fn resolve_goto_any_falls_back_to_the_last_missing_name_then_the_last_error() {
        let f = forms_fake();
        // neither exists as a file here: the scripted server says missing
        let g = resolve_goto_any(&session(f), &p("/srv"), &forms(&["'x'", "'y'"]), true).unwrap();
        assert!(g.missing);
        let f = forms_fake();
        let e =
            resolve_goto_any(&session(f), &p("/srv"), &forms(&["'x'", "'y'"]), false).unwrap_err();
        assert_eq!(e, "sh: cd: Not a directory");
        let f = FakeCmd::new(|_| fail(1, "sh: cd: nope: No such file or directory\n"));
        let e = resolve_goto_any(&session(f), &p("/srv"), &forms(&["a/b", "b"]), true).unwrap_err();
        assert_eq!(e, "sh: cd: nope: No such file or directory");
        assert!(resolve_goto_any(&session(forms_fake()), &p("/srv"), &[], true).is_err());
    }

    #[test]
    fn resolve_goto_any_stops_at_a_dead_connection() {
        let f = FakeCmd::new(|_| code(255));
        let e = resolve_goto_any(
            &session(Arc::clone(&f)),
            &p("/srv"),
            &forms(&["a", "b", "c"]),
            true,
        )
        .unwrap_err();
        assert_eq!(e, crate::session::disconnected_msg());
        assert_eq!(f.remote_cmds().len(), 1);
    }

    #[test]
    fn remote_op_messages_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(validate_name("a/b").unwrap_err(), "Invalid name");
            assert_eq!(
                delete_args(Path::new("rel"), &[OsString::from("x")]).unwrap_err(),
                "Delete refused: not an absolute path"
            );
            assert_eq!(
                delete_args(Path::new("/r"), &[]).unwrap_err(),
                "Nothing to delete"
            );
            assert_eq!(
                delete_args(Path::new("/r"), &[OsString::from("a/b")]).unwrap_err(),
                "Delete refused: invalid name \"a/b\""
            );
            // `/..` and the like never reach the server
            for name in ["", ".", "..", "/", "../x", "a\0b"] {
                for cwd in ["/", "/r"] {
                    let e = delete_args(Path::new(cwd), &[OsString::from(name)]).unwrap_err();
                    assert!(
                        e.starts_with("Delete refused: invalid name"),
                        "{name:?} {e}"
                    );
                }
            }
            assert_eq!(
                remote_dir_info(b"7\n"),
                Preview::Info("Remote directory · 7 items".into())
            );
            assert_eq!(
                ok_or_stderr(CmdOutput {
                    code: Some(5),
                    ..Default::default()
                })
                .unwrap_err(),
                "exit code 5"
            );
        });
    }

    #[test]
    fn chmod_keeps_every_line_the_server_says() {
        let fake = crate::testutil::FakeCmd::new(|_| {
            crate::testutil::fail(1, "chmod: a b: no\nchmod: 한 'c': no\n")
        });
        let s = crate::testutil::session(fake);
        let e = chmod(
            &s,
            0o644,
            false,
            &[PathBuf::from("/a b")],
            &AtomicBool::new(false),
        );
        assert_eq!(e, Err("chmod: a b: no\nchmod: 한 'c': no".into()));
    }
}
