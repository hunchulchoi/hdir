//! HDIR-505: copy and move between an SFTP panel and a local one
//! (docs/sftp.md sections 4 to 6). Blocking: the job worker's.

use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::fs_ops::{ConflictAction, OpOutcome, OpReport, Totals};
use crate::job::JobKind;
use crate::job_window::Mark;
use crate::platform::{os_from_bytes, remote_bytes};
use crate::session::{CMD_TIMEOUT, RemoteSession};
use crate::sftp::proto::{Attrs, FAILURE, FSYNC, OpenFlags, POSIX_RENAME, Request};
use crate::sftp::{Answer, Sftp, SftpError};
use crate::sftp_panel::{is_windows_home, join, wire};
use crate::transfer::{Placed, Placing, Received, Side, Stage, TransferCtl, TransferSpec};

/// Folders below the chosen item.
const DEPTH: usize = 200;
/// Entries of one chosen item from a server.
const ENTRIES: usize = 200_000;
/// WRITEs sent before the first answer is waited for.
const WRITES_AHEAD: usize = 8;
/// What removing a part file may take once the job has given up.
const CLEANUP: Duration = Duration::from_secs(5);

const TYPE: u32 = 0o170_000;
const DIR: u32 = 0o040_000;
const FILE: u32 = 0o100_000;
const LINK: u32 = 0o120_000;

pub fn server_to_server_msg() -> &'static str {
    crate::i18n::t(
        "서버끼리는 바로 보낼 수 없음: 이 컴퓨터를 거쳐 두 번에 나눠 복사하세요",
        "Servers cannot send to each other: copy through this computer in two steps",
    )
}

/// Whether a Windows server keeps a file of this name as it is. It says
/// "success" to the others, so nothing else tells.
pub fn windows_can_hold(name: &[u8]) -> bool {
    std::str::from_utf8(name).is_ok_and(|n| {
        !n.contains('/') && n != "." && n != ".." && crate::untar::windows_part_ok(n)
    })
}

/// Whether moving `full` would take the home folder, the root or a drive.
pub fn holds_home(full: &[u8], home: &[u8], windows: bool) -> bool {
    let plain = |p: &[u8]| {
        let mut p = p.to_vec();
        while p.last() == Some(&b'/') {
            p.pop();
        }
        if windows {
            p.make_ascii_lowercase();
        }
        p
    };
    let (full, home) = (plain(full), plain(home));
    let drive = windows && full.len() == 3 && full[2] == b':';
    full.is_empty()
        || drive
        || home
            .strip_prefix(full.as_slice())
            .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
}

/// The same for a source on this computer.
fn takes_home(source: &Path, home: &Path) -> bool {
    source.parent().is_none() || home.starts_with(source)
}

/// Why something does not go on.
enum Halt {
    /// This entry fails; the rest goes on.
    Entry(String),
    /// The job ends: the connection is gone, or what is there is unknown.
    Job(String),
    Cancelled,
}

impl From<SftpError> for Halt {
    fn from(e: SftpError) -> Halt {
        match e {
            SftpError::Cancelled => Halt::Cancelled,
            SftpError::Disconnected(_) | SftpError::TimedOut | SftpError::Unsure(_) => {
                Halt::Job(e.message())
            }
            e => Halt::Entry(e.message()),
        }
    }
}

impl From<std::io::Error> for Halt {
    fn from(e: std::io::Error) -> Halt {
        Halt::Entry(e.to_string())
    }
}

/// How one chosen item went.
#[derive(Default)]
struct Item {
    /// Entries that could not be copied.
    failed: Vec<String>,
    /// Entries that are not copied by design (links, junctions, pipes).
    left: Vec<String>,
    /// Entries the user (or a name taken meanwhile) kept as they were.
    skipped: usize,
}

impl Item {
    fn whole(&self) -> bool {
        self.failed.is_empty() && self.left.is_empty() && self.skipped == 0
    }
}

struct Job<'a> {
    spec: &'a TransferSpec,
    sftp: Sftp,
    windows: bool,
    home: Vec<u8>,
    ctl: &'a mut dyn TransferCtl,
    r: OpReport,
    /// What failed, for the outcome of a job that went to its end.
    failed: Vec<String>,
}

pub fn run(spec: &TransferSpec, ctl: &mut dyn TransferCtl) -> OpReport {
    let (session, up) = match (&spec.src, &spec.dst) {
        (Side::Local, Side::Remote(s)) => (s, true),
        (Side::Remote(s), Side::Local) => (s, false),
        _ => return OpReport::failed(server_to_server_msg()),
    };
    let sftp = match session.open_sftp_for_job() {
        Ok(c) => c,
        Err(e) => return OpReport::failed(e.message()),
    };
    let mut r = OpReport::failed("");
    r.outcome = OpOutcome::Done;
    let mut job = Job {
        spec,
        sftp,
        windows: is_windows_home(session.sftp_home()),
        home: session.sftp_home().to_vec(),
        ctl,
        r,
        failed: Vec::new(),
    };
    if up {
        job.up()
    } else {
        job.down(session)
    }
    let Job { mut r, failed, .. } = job;
    if r.outcome == OpOutcome::Done
        && let Some(first) = failed.first()
    {
        let more = failed.len() - 1;
        r.outcome = OpOutcome::Failed(if more == 0 {
            first.clone()
        } else {
            crate::tr!("{first} (외 {more}개)", "{first} (and {more} more)")
        });
    }
    r
}

fn changed_msg() -> String {
    crate::tr!(
        "읽는 동안 파일이 바뀜",
        "The file changed while it was read"
    )
}

fn too_deep_msg() -> String {
    crate::tr!("폴더가 너무 깊음", "The folders are too deep")
}

fn home_msg() -> String {
    crate::tr!(
        "홈 폴더, 루트, 드라이브는 옮길 수 없음",
        "The home folder, the root and a drive cannot be moved"
    )
}

fn linked_msg() -> String {
    crate::tr!(
        "연결된 폴더라 들어가지 않음",
        "A linked folder: not entered"
    )
}

/// A path of the server, for a text.
fn shown(path: &[u8]) -> String {
    crate::search_view::clean(&String::from_utf8_lossy(path))
}

fn child(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let mut p = dir.to_vec();
    if p.last() != Some(&b'/') {
        p.push(b'/');
    }
    p.extend_from_slice(name);
    p
}

fn kind(a: &Attrs) -> u32 {
    a.mode.unwrap_or(0) & TYPE
}

fn seconds(t: std::io::Result<SystemTime>) -> u32 {
    t.ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX))
}

#[cfg(unix)]
fn mode_of(m: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(m.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn mode_of(_: &fs::Metadata) -> Option<u32> {
    None
}

impl Job<'_> {
    fn cancelled(&self) -> Result<(), Halt> {
        if self.ctl.is_cancelled() {
            return Err(Halt::Cancelled);
        }
        Ok(())
    }

    /// Where a name is: `None` when it is free.
    fn look(&self, at: &[u8]) -> Result<Option<Attrs>, Halt> {
        match self.sftp.lstat(at, self.ctl.cancel_flag()) {
            Ok(a) => Ok(Some(a)),
            Err(SftpError::NoSuchFile) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether the folder at `at`, as `lstat` showed it, is a plain one. A
    /// Windows junction looks like it; only `FAILURE` to `readlink` tells
    /// (docs/sftp.md section 6).
    fn plain_folder(&self, at: &[u8]) -> Result<bool, Halt> {
        if !self.windows {
            return Ok(true);
        }
        match self.sftp.readlink(at, self.ctl.cancel_flag()) {
            Err(SftpError::Failure { code: FAILURE, .. }) => Ok(true),
            Err(e @ (SftpError::Cancelled | SftpError::Disconnected(_) | SftpError::TimedOut)) => {
                Err(e.into())
            }
            _ => Ok(false),
        }
    }

    /// Record how one chosen item ended; `false`: the job ends.
    fn settle(&mut self, src: PathBuf, item: Item, halt: Option<Halt>) -> bool {
        let name = src.file_name().unwrap_or_default().to_string_lossy();
        let name = crate::search_view::clean(&name);
        let mut item = item;
        match halt {
            Some(Halt::Entry(why)) => item.failed.push(format!("{name}: {why}")),
            Some(Halt::Job(why)) => {
                self.ctl.on_line(Mark::Failed, &src);
                self.r.warnings.extend(item.failed);
                self.r.warnings.extend(item.left);
                let why = format!("{name}: {why}");
                self.r.outcome = OpOutcome::Failed(why);
                return false;
            }
            Some(Halt::Cancelled) => {
                self.r.outcome = OpOutcome::Cancelled;
                return false;
            }
            None => {}
        }
        self.r.skipped += item.skipped;
        if item.whole() {
            self.ctl.on_line(Mark::Done, &src);
            self.r.copied += 1;
            self.r.done_sources.push(src.clone());
        } else if item.failed.is_empty() && item.left.is_empty() {
            self.ctl.on_line(Mark::Skipped, &src);
        } else {
            self.ctl.on_line(Mark::Failed, &src);
            self.r.partial += 1;
            self.failed.extend(item.failed.iter().cloned());
            self.r.warnings.extend(item.failed);
            self.r.warnings.extend(item.left);
        }
        self.ctl.on_item_done(&src);
        true
    }

    // ---- into the server ----

    fn up(&mut self) {
        let spec = self.spec;
        let dest = wire(&remote_bytes(spec.dest_dir.as_os_str()), self.windows);
        match self.sftp.stat(&dest, self.ctl.cancel_flag()) {
            Ok(a) if kind(&a) == DIR => {}
            _ => {
                self.r.outcome =
                    OpOutcome::Failed(crate::tr!("대상 폴더 없음", "Destination folder missing"));
                return;
            }
        }
        let sources: Vec<PathBuf> = spec.names.iter().map(|n| spec.src_dir.join(n)).collect();
        let bytes = sources.iter().map(|p| self.size_of(p)).sum();
        self.ctl.started(Totals {
            files: spec.names.len() as u64,
            bytes,
        });
        for (name, src) in spec.names.iter().zip(sources) {
            if self.ctl.is_cancelled() {
                self.r.outcome = OpOutcome::Cancelled;
                return;
            }
            self.ctl.on_progress(0, &src);
            let mut item = Item::default();
            let is_move = spec.kind == JobKind::Move;
            // as it was before anything was read: a move takes only that
            let before = is_move
                .then(|| crate::transfer::local_stamp(&src, self.ctl.cancel_flag()))
                .flatten();
            let went = if is_move && dirs::home_dir().is_some_and(|h| takes_home(&src, &h)) {
                Err(Halt::Entry(home_msg()))
            } else {
                self.send(&src, name, &dest, 0, &mut item)
            };
            let halt = went.err();
            if is_move && halt.is_none() && item.whole() {
                let now = crate::transfer::local_stamp(&src, self.ctl.cancel_flag());
                if before.is_none() || now != before {
                    item.left.push(crate::tr!(
                        "원본이 바뀌어 지우지 않음: {}",
                        "Source kept, it has changed: {}",
                        crate::platform::shown(&src)
                    ));
                } else if let Err(e) = crate::transfer::delete_source(spec, name, self.ctl.finder())
                {
                    item.left.push(e);
                }
            }
            if !self.settle(src, item, halt) {
                return;
            }
        }
    }

    /// The bytes of the files at `path`, for the progress bar.
    fn size_of(&self, path: &Path) -> u64 {
        let mut sum = 0;
        let mut todo = vec![path.to_path_buf()];
        while let Some(p) = todo.pop() {
            if self.ctl.is_cancelled() {
                break;
            }
            match fs::symlink_metadata(&p) {
                Ok(m) if m.is_file() => sum += m.len(),
                Ok(m) if m.is_dir() => {
                    let inside = fs::read_dir(&p).into_iter().flatten().flatten();
                    todo.extend(inside.map(|e| e.path()));
                }
                _ => {}
            }
        }
        sum
    }

    /// Send `local` as `name` into the server's folder `into`.
    fn send(
        &mut self,
        local: &Path,
        name: &OsStr,
        into: &[u8],
        depth: usize,
        item: &mut Item,
    ) -> Result<(), Halt> {
        self.cancelled()?;
        let bytes = remote_bytes(name);
        if self.windows && !windows_can_hold(&bytes) {
            return Err(Halt::Entry(crate::tr!(
                "Windows 서버가 그대로 만들 수 없는 이름이라 보내지 않음",
                "Not sent: a Windows server cannot make this name as it is"
            )));
        }
        if depth > DEPTH {
            return Err(Halt::Entry(too_deep_msg()));
        }
        let at = child(into, &bytes);
        let meta = fs::symlink_metadata(local)?;
        if meta.is_dir() {
            self.send_folder(local, &meta, &at, depth, item)
        } else if meta.is_file() {
            self.send_entry(local, into, &at, depth, item, None)
        } else if meta.file_type().is_symlink() {
            // a target written for this system means nothing elsewhere
            if self.windows || cfg!(windows) {
                item.left.push(crate::tr!(
                    "링크는 보내지 않음: {}",
                    "A link is not sent: {}",
                    crate::platform::shown(local)
                ));
                return Ok(());
            }
            let target = fs::read_link(local)?;
            let target = remote_bytes(target.as_os_str()).into_owned();
            self.send_entry(local, into, &at, depth, item, Some(target))
        } else {
            item.left.push(crate::tr!(
                "특수 파일은 옮기지 않음: {}",
                "Special files are not moved: {}",
                crate::platform::shown(local)
            ));
            Ok(())
        }
    }

    fn send_folder(
        &mut self,
        local: &Path,
        meta: &fs::Metadata,
        at: &[u8],
        depth: usize,
        item: &mut Item,
    ) -> Result<(), Halt> {
        let made = match self.look(at)? {
            None => {
                self.sftp.mkdir(at, Some(0o700), self.ctl.cancel_flag())?;
                true
            }
            Some(a) if kind(&a) == DIR => {
                if !self.plain_folder(at)? {
                    return Err(Halt::Entry(linked_msg()));
                }
                false
            }
            Some(a) if kind(&a) == LINK => {
                let leads = self.sftp.stat(at, self.ctl.cancel_flag());
                return Err(Halt::Entry(match leads {
                    Ok(a) if kind(&a) == DIR => linked_msg(),
                    _ => crate::tr!(
                        "파일이 있어 폴더를 만들 수 없음",
                        "A file is in the way of the folder"
                    ),
                }));
            }
            Some(_) => {
                return Err(Halt::Entry(crate::tr!(
                    "파일이 있어 폴더를 만들 수 없음",
                    "A file is in the way of the folder"
                )));
            }
        };
        let mut names: Vec<OsString> = Vec::new();
        for e in fs::read_dir(local)? {
            let e = e?;
            if !crate::apple_double::is_companion(&e.path()) {
                names.push(e.file_name());
            }
        }
        names.sort();
        for name in names {
            let path = local.join(&name);
            match self.send(&path, &name, at, depth + 1, item) {
                Ok(()) => {}
                Err(Halt::Entry(why)) => {
                    item.failed
                        .push(format!("{}: {why}", crate::platform::shown(&path)));
                }
                Err(halt) => return Err(halt),
            }
        }
        // one that was there keeps its own times and rights
        if made {
            let time = seconds(meta.modified());
            let attrs = Attrs {
                mode: mode_of(meta).filter(|_| !self.windows),
                times: Some((time, time)),
                ..Attrs::default()
            };
            if let Err(e) = self.sftp.setstat(at, &attrs, self.ctl.cancel_flag()) {
                self.warn_attrs(at, e)?;
            }
        }
        Ok(())
    }

    /// Times and rights are not worth failing a copied file over.
    fn warn_attrs(&mut self, at: &[u8], e: SftpError) -> Result<(), Halt> {
        match e.into() {
            Halt::Entry(why) => {
                self.r.warnings.push(crate::tr!(
                    "시각·권한을 옮기지 못함: {}: {why}",
                    "Times and rights not kept: {}: {why}",
                    shown(at)
                ));
                Ok(())
            }
            halt => Err(halt),
        }
    }

    /// A file, or a link with the text `link`: made as a part file beside its
    /// place and renamed there once it is whole.
    fn send_entry(
        &mut self,
        local: &Path,
        into: &[u8],
        at: &[u8],
        depth: usize,
        item: &mut Item,
        link: Option<Vec<u8>>,
    ) -> Result<(), Halt> {
        let replace = match self.look(at)? {
            None => false,
            Some(a) => {
                let folder = match kind(&a) {
                    DIR => true,
                    LINK => matches!(
                        self.sftp.stat(at, self.ctl.cancel_flag()),
                        Ok(a) if kind(&a) == DIR
                    ),
                    FILE => false,
                    _ => {
                        return Err(Halt::Entry(crate::remote_ops::special_file().into()));
                    }
                };
                if folder {
                    return Err(Halt::Entry(crate::tr!(
                        "폴더가 있어 덮어쓸 수 없음",
                        "A folder is in the way"
                    )));
                }
                match self
                    .ctl
                    .on_conflict(Path::new(&*os_from_bytes(at.to_vec())))
                {
                    ConflictAction::Skip => {
                        item.skipped += 1;
                        return Ok(());
                    }
                    ConflictAction::Cancel => return Err(Halt::Cancelled),
                    ConflictAction::Overwrite if self.sftp.has(POSIX_RENAME) => true,
                    ConflictAction::Overwrite => {
                        return Err(Halt::Entry(crate::tr!(
                            "이 서버는 파일을 바꿔치기할 수 없음",
                            "This server cannot replace files"
                        )));
                    }
                }
            }
        };
        let random = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let part = child(into, format!(".hdir-part-{random:016x}").as_bytes());
        let made = match &link {
            Some(target) => self
                .sftp
                .symlink(target, &part, self.ctl.cancel_flag())
                .map(|()| None)
                .map_err(Halt::from),
            None => self.write(local, &part).map(Some),
        };
        let size = match made {
            Ok(size) => size,
            Err(halt) => return Err(self.drop_part(&part, halt)),
        };
        if let Err(halt) = self.cancelled() {
            return Err(self.drop_part(&part, halt));
        }
        let renamed = if replace {
            self.sftp.posix_rename(&part, at, self.ctl.cancel_flag())
        } else {
            self.sftp.rename(&part, at, self.ctl.cancel_flag())
        };
        match renamed {
            Ok(()) => {}
            // no answer: look what is there before saying anything
            Err(e @ SftpError::Unsure(_)) => {
                let never = AtomicBool::new(false);
                let there = self.sftp.lstat(at, &never);
                let gone = matches!(self.sftp.lstat(&part, &never), Err(SftpError::NoSuchFile));
                let whole = there.is_ok_and(|a| size.is_none_or(|n| a.size == Some(n)));
                if !(gone && whole) {
                    return Err(self.drop_part(&part, e.into()));
                }
            }
            Err(e) => {
                // taken since it was looked at: theirs stays
                let taken = !replace
                    && matches!(e, SftpError::Failure { .. })
                    && matches!(self.look(at), Ok(Some(_)));
                let halt = self.drop_part(&part, e.into());
                if taken && !matches!(halt, Halt::Job(_)) {
                    item.skipped += 1;
                    self.r.warnings.push(crate::tr!(
                        "대상에 같은 이름이 새로 생겨 건너뜀: {}",
                        "Skipped: the same name just appeared in the destination: {}",
                        shown(at)
                    ));
                    return Ok(());
                }
                return Err(halt);
            }
        }
        self.r.overwritten += usize::from(replace);
        if depth > 0 {
            self.ctl.on_file_done(local);
        }
        Ok(())
    }

    /// Remove a part file, whatever stopped the job; nothing else.
    fn drop_part(&mut self, part: &[u8], halt: Halt) -> Halt {
        let never = AtomicBool::new(false);
        let gone = self
            .sftp
            .send(Request::Remove { path: part }, &never)
            .and_then(|p| p.wait(CLEANUP, &never));
        if !matches!(gone, Ok(_) | Err(SftpError::NoSuchFile)) {
            self.r.warnings.push(crate::tr!(
                "임시 파일이 남았을 수 있음: {}",
                "A part file may be left: {}",
                shown(part)
            ));
        }
        halt
    }

    /// Write the file `local` to the new file `part`, several requests in
    /// flight; how many bytes.
    fn write(&mut self, local: &Path, part: &[u8]) -> Result<u64, Halt> {
        let mut file = open_plain(local)?;
        let before = file.metadata()?;
        if !before.is_file() {
            return Err(Halt::Entry(changed_msg()));
        }
        let flags = OpenFlags {
            write: true,
            create: true,
            excl: true,
            ..OpenFlags::default()
        };
        let handle = self
            .sftp
            .open(part, flags, Some(0o600), self.ctl.cancel_flag())?;
        let sent = self.fill(&mut file, &handle, local, &before, part);
        let never = AtomicBool::new(false);
        match sent {
            Ok(sent) => {
                self.sftp.close(handle, self.ctl.cancel_flag())?;
                Ok(sent)
            }
            Err(halt) => {
                // Windows removes no open file
                let _ = self
                    .sftp
                    .send(
                        Request::Close {
                            handle: handle.bytes(),
                        },
                        &never,
                    )
                    .and_then(|p| p.wait(CLEANUP, &never));
                Err(halt)
            }
        }
    }

    fn fill(
        &mut self,
        file: &mut fs::File,
        handle: &crate::sftp::Handle,
        local: &Path,
        before: &fs::Metadata,
        part: &[u8],
    ) -> Result<u64, Halt> {
        let mut buf = vec![0; self.sftp.max_write()];
        let mut flying = VecDeque::new();
        let mut sent = 0;
        let mut end = false;
        loop {
            while !end && flying.len() < WRITES_AHEAD {
                self.cancelled()?;
                // no further than the size it had: a file that grows would
                // never end
                let want = (before.len() - sent).min(buf.len() as u64) as usize;
                let n = if want == 0 {
                    0
                } else {
                    file.read(&mut buf[..want])?
                };
                if n == 0 {
                    end = true;
                    break;
                }
                let request = Request::Write {
                    handle: handle.bytes(),
                    offset: sent,
                    data: &buf[..n],
                };
                let pending = self.sftp.send(request, self.ctl.cancel_flag())?;
                flying.push_back((n as u64, pending));
                sent += n as u64;
            }
            let Some((n, pending)) = flying.pop_front() else {
                break;
            };
            match pending.wait(CMD_TIMEOUT, self.ctl.cancel_flag())? {
                Answer::Status { .. } => {}
                _ => return Err(SftpError::BadAnswer.into()),
            }
            self.ctl.on_progress(n, local);
        }
        let now = file.metadata()?;
        if sent != before.len()
            || now.len() != before.len()
            || now.modified().ok() != before.modified().ok()
        {
            return Err(Halt::Entry(changed_msg()));
        }
        if self.sftp.has(FSYNC) {
            self.sftp.fsync(handle, self.ctl.cancel_flag())?;
        }
        if self.sftp.fstat(handle, self.ctl.cancel_flag())?.size != Some(sent) {
            return Err(Halt::Entry(crate::tr!(
                "서버에 쓴 크기가 다름",
                "The server has another size than was sent"
            )));
        }
        let time = seconds(before.modified());
        let attrs = Attrs {
            mode: mode_of(before).filter(|_| !self.windows),
            times: Some((time, time)),
            ..Attrs::default()
        };
        if let Err(e) = self.sftp.fsetstat(handle, &attrs, self.ctl.cancel_flag()) {
            self.warn_attrs(part, e)?;
        }
        Ok(sent)
    }
}

/// Open a file to send; a link or a pipe put there since it was looked at is
/// not followed or waited for.
fn open_plain(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

mod down;

#[cfg(test)]
mod tests;
