//! From the server. Everything it says is untrusted: names are checked,
//! files are made new in a private folder, links are made after all files and
//! never followed.

use super::*;
use crate::sftp_panel::{NotRead, Sink, open_file};

/// One entry of the server, as it was looked at.
struct Node {
    /// Its path on the server.
    at: Vec<u8>,
    name: OsString,
    what: What,
}

enum What {
    Folder {
        mode: Option<u32>,
        mtime: Option<u32>,
        inside: Vec<Node>,
    },
    File {
        size: u64,
        mode: Option<u32>,
        /// (size, mtime) as it was read, for a move.
        read: Option<(u64, Option<u32>)>,
    },
    Link(Vec<u8>),
}

fn bytes_of(node: &Node) -> u64 {
    match &node.what {
        What::Folder { inside, .. } => inside.iter().map(bytes_of).sum(),
        What::File { size, .. } => *size,
        What::Link(_) => 0,
    }
}

/// Whether a name of the server can be a file of this computer.
fn usable(name: &[u8]) -> bool {
    if name.is_empty() || name == b"." || name == b".." {
        return false;
    }
    if name.contains(&b'/') || name.contains(&0) {
        return false;
    }
    if cfg!(windows) && !windows_can_hold(name) {
        return false;
    }
    crate::platform::usable_remote_name(&os_from_bytes(name.to_vec()))
}

fn time(mtime: u32) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(u64::from(mtime))
}

impl Job<'_> {
    pub(super) fn down(&mut self, session: &RemoteSession) {
        let spec = self.spec;
        let real = match crate::transfer::dest_dir_ok(&Side::Local, &spec.dest_dir) {
            Ok(Some(real)) => real,
            Ok(None) => return,
            Err(e) => {
                self.r.outcome = OpOutcome::Failed(e);
                return;
            }
        };
        let from = wire(&remote_bytes(spec.src_dir.as_os_str()), self.windows);
        // a server that is this computer: a move within one folder would
        // delete what it has just received
        if spec.kind == JobKind::Move
            && let Err(why) = self.other_folder(&real, &from)
        {
            self.r.outcome = why;
            return;
        }
        let mut plans = Vec::new();
        for name in &spec.names {
            let mut item = Item::default();
            let bytes = remote_bytes(name);
            let at = child(&from, &bytes);
            let mut count = 0;
            let planned = if spec.kind == JobKind::Move && holds_home(&at, &self.home, self.windows)
            {
                Err(Halt::Entry(home_msg()))
            } else if !usable(&bytes) {
                Err(Halt::Entry(crate::tr!(
                    "이 컴퓨터에 만들 수 없는 이름",
                    "A name this computer cannot make"
                )))
            } else {
                self.plan(&at, name.clone(), 0, &mut count, &mut item)
            };
            let stop = matches!(planned, Err(Halt::Cancelled | Halt::Job(_)));
            plans.push((join(&spec.src_dir, name), item, planned));
            if stop {
                break;
            }
        }
        let bytes = plans
            .iter()
            .filter_map(|(_, _, p)| p.as_ref().ok()?.as_ref())
            .map(bytes_of)
            .sum();
        self.ctl.started(Totals {
            files: spec.names.len() as u64,
            bytes,
        });
        let mut incoming = Received::new();
        for (src, mut item, planned) in plans {
            if self.ctl.is_cancelled() {
                self.r.outcome = OpOutcome::Cancelled;
                break;
            }
            self.ctl.on_progress(0, &src);
            let halt = match planned {
                Ok(Some(mut node)) => self
                    .receive(session, &real, &mut node, &mut item, &mut incoming)
                    .err(),
                Ok(None) => None,
                Err(halt) => Some(halt),
            };
            if !self.settle(src, item, halt) {
                break;
            }
        }
        incoming.finish(self.ctl, &mut self.r);
    }

    /// `Err` when the server's folder `from` is the local folder `real`.
    fn other_folder(&self, real: &Path, from: &[u8]) -> Result<(), OpOutcome> {
        let failed = |e: std::io::Error| OpOutcome::Failed(e.to_string());
        let mark = tempfile::Builder::new()
            .prefix(".hdir-mark-")
            .tempfile_in(real)
            .map_err(failed)?;
        let name = remote_bytes(mark.path().file_name().unwrap_or_default()).into_owned();
        match self.sftp.lstat(&child(from, &name), self.ctl.cancel_flag()) {
            Err(SftpError::NoSuchFile) => Ok(()),
            Ok(_) => Err(OpOutcome::Failed(crate::tr!(
                "같은 폴더로는 옮길 수 없음",
                "Cannot move into the same folder"
            ))),
            Err(SftpError::Cancelled) => Err(OpOutcome::Cancelled),
            Err(e) => Err(OpOutcome::Failed(e.message())),
        }
    }

    /// Look at the entry at `at` and all below it. `None`: it is left out.
    fn plan(
        &mut self,
        at: &[u8],
        name: OsString,
        depth: usize,
        count: &mut usize,
        item: &mut Item,
    ) -> Result<Option<Node>, Halt> {
        self.cancelled()?;
        let attrs = self.sftp.lstat(at, self.ctl.cancel_flag())?;
        self.plan_entry(at.to_vec(), name, &attrs, depth, count, item)
    }

    fn plan_entry(
        &mut self,
        at: Vec<u8>,
        name: OsString,
        attrs: &Attrs,
        depth: usize,
        count: &mut usize,
        item: &mut Item,
    ) -> Result<Option<Node>, Halt> {
        let what = match kind(attrs) {
            DIR => {
                if depth >= DEPTH {
                    return Err(Halt::Entry(too_deep_msg()));
                }
                if !self.plain_folder(&at)? {
                    item.left.push(format!("{}: {}", linked_msg(), shown(&at)));
                    return Ok(None);
                }
                What::Folder {
                    mode: attrs.mode.filter(|_| !self.windows),
                    mtime: attrs.times.map(|t| t.1),
                    inside: self.plan_folder(&at, depth, count, item)?,
                }
            }
            FILE => What::File {
                size: attrs.size.unwrap_or(0),
                mode: attrs.mode.filter(|_| !self.windows),
                read: None,
            },
            LINK if cfg!(unix) => What::Link(self.sftp.readlink(&at, self.ctl.cancel_flag())?),
            LINK => {
                item.left.push(crate::tr!(
                    "링크는 받지 않음: {}",
                    "A link is not received: {}",
                    shown(&at)
                ));
                return Ok(None);
            }
            _ => {
                item.left.push(crate::tr!(
                    "특수 파일은 옮기지 않음: {}",
                    "Special files are not moved: {}",
                    shown(&at)
                ));
                return Ok(None);
            }
        };
        Ok(Some(Node { at, name, what }))
    }

    fn plan_folder(
        &mut self,
        at: &[u8],
        depth: usize,
        count: &mut usize,
        item: &mut Item,
    ) -> Result<Vec<Node>, Halt> {
        let (entries, more) = self
            .sftp
            .read_dir(at, ENTRIES - *count, self.ctl.cancel_flag())?;
        *count += entries.len();
        if more {
            return Err(Halt::Entry(crate::tr!(
                "항목이 너무 많음",
                "Too many entries"
            )));
        }
        let mut seen = HashSet::new();
        let mut inside = Vec::new();
        for entry in entries {
            self.cancelled()?;
            if !seen.insert(entry.name.clone()) {
                return Err(Halt::Entry(crate::tr!(
                    "같은 이름이 두 번 나옴: {}",
                    "A name comes twice: {}",
                    shown(&entry.name)
                )));
            }
            if !usable(&entry.name) {
                item.left.push(crate::tr!(
                    "이 컴퓨터에 만들 수 없는 이름이라 받지 않음: {}",
                    "Not received, this computer cannot make the name: {}",
                    shown(&child(at, &entry.name))
                ));
                continue;
            }
            let path = child(at, &entry.name);
            let name = os_from_bytes(entry.name);
            if let Some(node) = self.plan_entry(path, name, &entry.attrs, depth + 1, count, item)? {
                inside.push(node);
            }
        }
        Ok(inside)
    }

    /// Make `node` in a private folder, move it into `real`, and for a move
    /// delete on the server what was copied.
    fn receive(
        &mut self,
        session: &RemoteSession,
        real: &Path,
        node: &mut Node,
        item: &mut Item,
        incoming: &mut Received,
    ) -> Result<(), Halt> {
        let dest = real.join(&node.name);
        let mut replace = false;
        match fs::symlink_metadata(&dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(there) => {
                if there.is_dir() || matches!(node.what, What::Folder { .. }) {
                    item.skipped += 1;
                    self.r.warnings.push(crate::tr!(
                        "폴더는 덮어쓸 수 없어 건너뜀: {}",
                        "Skipped: a folder cannot be overwritten: {}",
                        node.name.to_string_lossy()
                    ));
                    return Ok(());
                }
                match self.ctl.on_conflict(&self.spec.dest_dir.join(&node.name)) {
                    ConflictAction::Overwrite => replace = true,
                    ConflictAction::Skip => {
                        item.skipped += 1;
                        return Ok(());
                    }
                    ConflictAction::Cancel => return Err(Halt::Cancelled),
                }
            }
        }
        let stage = crate::transfer::local_stage(real)?;
        let staged = stage.path().join(&node.name);
        let mut links = Vec::new();
        let mut folders = Vec::new();
        // what fails here leaves nothing: the stage goes with it
        self.build(session, &staged, node, 0, &mut links, &mut folders)?;
        for (path, target) in links {
            make_link(&target, &path)?;
        }
        // a folder's rights and time last, the deepest first
        for (path, mode, mtime) in folders.into_iter().rev() {
            finish_folder(&path, mode, mtime)?;
        }
        self.cancelled()?;
        if replace {
            crate::transfer::flush_staged(&*crate::durable::disk(), &staged, &dest)?;
        }
        let how = Placing {
            replace,
            ..Placing::default()
        };
        let name = node.name.clone();
        let stage = Stage::Local(stage, real.to_path_buf());
        match crate::transfer::place(stage, &name, how, None).map_err(Halt::Entry)? {
            Placed::Done(warning) => self.r.warnings.extend(warning),
            _ => {
                item.skipped += 1;
                self.r.warnings.push(crate::tr!(
                    "대상에 같은 이름이 새로 생겨 건너뜀: {}",
                    "Skipped: the same name just appeared in the destination: {}",
                    name.to_string_lossy()
                ));
                return Ok(());
            }
        }
        self.r.overwritten += usize::from(replace);
        incoming.take_in(&dest, self.ctl);
        if self.spec.kind == JobKind::Move && item.failed.is_empty() {
            // the sources go only once the copy is on the disk
            if incoming.flush_or_end(self.ctl, &mut self.r) {
                self.cancelled()?;
                self.ctl.on_deleting(Some((
                    self.r.copied + self.r.partial + 1,
                    self.spec.names.len(),
                )));
                let gone = self.delete(node, item);
                self.ctl.on_deleting(None);
                gone?;
            }
        }
        Ok(())
    }

    /// Make `node` at `path`, which is not there yet.
    fn build(
        &mut self,
        session: &RemoteSession,
        path: &Path,
        node: &mut Node,
        depth: usize,
        links: &mut Vec<(PathBuf, Vec<u8>)>,
        folders: &mut Vec<(PathBuf, Option<u32>, Option<u32>)>,
    ) -> Result<(), Halt> {
        self.cancelled()?;
        match &mut node.what {
            What::Folder {
                mode,
                mtime,
                inside,
            } => {
                make_folder(path, *mode)?;
                folders.push((path.to_path_buf(), *mode, *mtime));
                for n in inside {
                    let below = path.join(&n.name);
                    self.build(session, &below, n, depth + 1, links, folders)?;
                }
            }
            What::Link(target) => links.push((path.to_path_buf(), target.clone())),
            What::File { mode, read, .. } => {
                *read = Some(self.fetch(session, &node.at, path, *mode)?);
                if depth > 0 {
                    self.ctl.on_file_done(path);
                }
            }
        }
        Ok(())
    }

    /// The file at `at` into the new file `path`; its (size, mtime) as it was
    /// opened.
    fn fetch(
        &mut self,
        session: &RemoteSession,
        at: &[u8],
        path: &Path,
        mode: Option<u32>,
    ) -> Result<(u64, Option<u32>), Halt> {
        let read = |e: NotRead| match e {
            NotRead::Sftp(e) => Halt::from(e),
            e => Halt::Entry(e.message(session)),
        };
        // a link put there since it was looked at is not what was chosen
        if !matches!(self.look(at)?, Some(a) if kind(&a) == FILE) {
            return Err(Halt::Entry(changed_msg()));
        }
        let file = open_file(&self.sftp, at, self.ctl.cancel_flag()).map_err(read)?;
        let before = file.stat(self.ctl.cancel_flag()).map_err(read)?;
        let size = before.size.unwrap_or(0);
        let mut to = Counted {
            file: create_new(path, mode)?,
            ctl: &mut *self.ctl,
            path,
        };
        let got = file.copy_into(size, &mut to).map_err(read);
        // Esc is told as Esc, whatever it broke off
        if to.ctl.is_cancelled() {
            return Err(Halt::Cancelled);
        }
        let got = got?;
        if got != size {
            return Err(Halt::Entry(changed_msg()));
        }
        let mtime = before.times.map(|t| t.1);
        if let Some(mtime) = mtime {
            to.file.set_modified(time(mtime))?;
        }
        Ok((size, mtime))
    }

    /// Delete on the server what was copied, one entry at a time, each only
    /// if it is still what was read. A folder that keeps something stays.
    fn delete(&mut self, node: &Node, item: &mut Item) -> Result<(), Halt> {
        self.cancelled()?;
        let now = self.look(&node.at)?;
        let gone = match &node.what {
            What::Folder { inside, .. } => {
                let plain =
                    matches!(&now, Some(a) if kind(a) == DIR) && self.plain_folder(&node.at)?;
                if plain {
                    for n in inside {
                        self.delete(n, item)?;
                    }
                    Some(self.sftp.rmdir(&node.at, self.ctl.cancel_flag()))
                } else {
                    None
                }
            }
            What::File { read, .. } => {
                let same = matches!((&now, read), (Some(a), Some((size, mtime)))
                    if kind(a) == FILE && a.size == Some(*size) && a.times.map(|t| t.1) == *mtime);
                same.then(|| self.sftp.remove(&node.at, self.ctl.cancel_flag()))
            }
            What::Link(target) => {
                let same = matches!(&now, Some(a) if kind(a) == LINK)
                    && self
                        .sftp
                        .readlink(&node.at, self.ctl.cancel_flag())
                        .is_ok_and(|t| t == *target);
                same.then(|| self.sftp.remove(&node.at, self.ctl.cancel_flag()))
            }
        };
        let why = match gone {
            Some(Ok(())) => return Ok(()),
            Some(Err(e)) => match Halt::from(e) {
                Halt::Entry(why) => why,
                halt => return Err(halt),
            },
            None => crate::tr!("바뀌었음", "it has changed"),
        };
        item.left.push(crate::tr!(
            "원본을 지우지 않음: {}: {why}",
            "Source kept: {}: {why}",
            shown(&node.at)
        ));
        Ok(())
    }
}

/// Writes to the file and tells the job.
struct Counted<'a> {
    file: fs::File,
    ctl: &'a mut dyn TransferCtl,
    path: &'a Path,
}

impl Sink for Counted<'_> {
    fn put(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        std::io::Write::write_all(&mut self.file, bytes)?;
        self.ctl.on_progress(bytes.len() as u64, self.path);
        // Esc between two answers that are both here already
        if self.ctl.is_cancelled() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }
    fn cancel(&self) -> &AtomicBool {
        self.ctl.cancel_flag()
    }
}

/// Private while it fills, and never more open than `mode` (the umask of this
/// user comes on top).
fn make_folder(path: &Path, mode: Option<u32>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(mode.map_or(0o777, |m| m & 0o777 | 0o700))
            .create(path)
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        fs::create_dir(path)
    }
}

fn create_new(path: &Path, mode: Option<u32>) -> std::io::Result<fs::File> {
    let mut o = fs::File::options();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // never setuid, setgid or sticky
        o.mode(mode.map_or(0o666, |m| m & 0o777));
    }
    #[cfg(not(unix))]
    let _ = mode;
    o.open(path)
}

fn finish_folder(path: &Path, mode: Option<u32>, mtime: Option<u32>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(mtime) = mtime {
            fs::File::open(path)?.set_modified(time(mtime))?;
        }
        if let Some(mode) = mode {
            // what the owner was lent while it filled is taken back
            let now = fs::metadata(path)?.permissions().mode() & 0o777;
            fs::set_permissions(path, fs::Permissions::from_mode(now & mode))?;
        }
    }
    #[cfg(not(unix))]
    let _ = (path, mode, mtime);
    Ok(())
}

#[cfg(unix)]
fn make_link(target: &[u8], path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(os_from_bytes(target.to_vec()), path)
}

#[cfg(not(unix))]
fn make_link(_: &[u8], _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}
