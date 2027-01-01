//! From the server. Everything it says is untrusted: names are checked,
//! files are made new in a private folder, links are made after all files and
//! never followed. On Windows, what others could not read on the server stays
//! private when it leaves that folder.

use super::*;
use crate::sftp::Cut;
use crate::sftp_panel::{NotRead, Sink, open_file};

/// Which file a path names, whatever it is called.
#[cfg(unix)]
pub(super) type Id = (u64, u64);
#[cfg(windows)]
pub(super) type Id = crate::platform::ItemId;

#[cfg(test)]
thread_local! {
    /// A file system that has no numbers for its files.
    pub(super) static NO_ID: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A disk that keeps no access rules.
    #[cfg(windows)]
    pub(super) static NO_RULES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn stage_in(dir: &Path) -> std::io::Result<crate::transfer::LocalStage> {
    #[cfg(all(test, windows))]
    if NO_RULES.get() {
        return crate::transfer::LocalStage::create(crate::transfer::STAGE_PREFIX, dir, false);
    }
    crate::transfer::local_stage(dir)
}

/// Whether other users of the server cannot read a file of this mode, or list
/// and enter such a folder; the same as [`crate::transfer::private_scan_cmd`]
/// asks a server with `sh`. A server that tells no mode closes nothing.
pub(super) fn closed(mode: Option<u32>, dir: bool) -> bool {
    mode.is_some_and(|m| {
        let all = if dir { 0o005 } else { 0o004 };
        m & all != all
    })
}

/// `list` without what is in a folder that is itself on it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn outermost(mut list: Vec<PathBuf>) -> Vec<PathBuf> {
    // a folder comes right before all that is in it
    list.sort();
    list.dedup_by(|p, folder| p.starts_with(folder));
    list
}

fn id_of(path: &Path) -> Option<Id> {
    #[cfg(test)]
    if NO_ID.get() {
        return None;
    }
    number_of(path)
}

#[cfg(unix)]
fn number_of(path: &Path) -> Option<Id> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path).ok()?;
    Some((m.dev(), m.ino()))
}

#[cfg(windows)]
fn number_of(path: &Path) -> Option<Id> {
    crate::platform::ItemId::of_path(path).ok()
}

fn same_name_msg() -> String {
    crate::tr!(
        "이 작업이 방금 쓴 파일과 같은 이름이라 받지 않음(대소문자나 글자 조합만 다름)",
        "Not received: the same name as a file this job has just written (only letter case or composition differs)"
    )
}

/// What was to be made new is there: two names of the server are one here.
fn made(e: std::io::Error, path: &Path) -> Halt {
    if e.kind() == std::io::ErrorKind::AlreadyExists {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        return Halt::Entry(format!("{}: {name}", same_name_msg()));
    }
    e.into()
}

/// One entry of the server, as it was looked at. Its path is that of its
/// folder and its name.
struct Node {
    name: OsString,
    what: What,
}

/// (size, mtime) of a file as it was opened.
type Opened = (u64, Option<u32>);

enum What {
    Folder {
        mode: Option<u32>,
        mtime: Option<u32>,
        inside: Vec<Node>,
    },
    File {
        size: u64,
        mode: Option<u32>,
        /// As it was opened, for a move; `None` also when it changed while
        /// it was read.
        read: Option<Opened>,
    },
    Link(Vec<u8>),
}

fn no_size() -> Halt {
    Halt::Entry(crate::tr!(
        "서버가 크기를 알려 주지 않음",
        "The server does not say the size"
    ))
}

/// What is made once the files are there.
#[derive(Default)]
struct Later {
    links: Vec<(PathBuf, Vec<u8>)>,
    /// (path, mode, mtime)
    folders: Vec<(PathBuf, Option<u32>, Option<u32>)>,
    /// Windows: what is [`closed`] on the server.
    closed: Vec<PathBuf>,
    /// Windows: whether some folder's mode could not be read again.
    #[cfg_attr(not(windows), allow(dead_code))]
    unsure: bool,
}

fn bytes_of(node: &Node) -> u64 {
    match &node.what {
        What::Folder { inside, .. } => inside
            .iter()
            .fold(0, |sum, n| sum.saturating_add(bytes_of(n))),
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
        // where the sources really are: the home is told the same way
        let really =
            (spec.kind == JobKind::Move).then(|| self.sftp.realpath(&from, self.ctl.cancel_flag()));
        let mut plans = Vec::new();
        for name in &spec.names {
            let mut item = Item::default();
            let bytes = remote_bytes(name);
            let at = child(&from, &bytes);
            let refused = match &really {
                Some(Ok(dir)) => {
                    holds_home(&child(dir, &bytes), &self.home, self.windows).then(home_msg)
                }
                Some(Err(e)) => Some(e.message()),
                None => None,
            };
            let refused = match refused {
                None if really.is_some() && self.windows => {
                    crate::sftp_ops::move_refused(&self.sftp, &from, &bytes)
                        .unwrap_or_else(|e| Some(e.message()))
                }
                refused => refused,
            };
            let planned = if let Some(why) = refused {
                Err(Halt::Entry(why))
            } else if !usable(&bytes) {
                Err(Halt::Entry(crate::tr!(
                    "이 컴퓨터에 만들 수 없는 이름",
                    "A name this computer cannot make"
                )))
            } else {
                self.plan(&at, name.clone(), 0, &mut item)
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
            .fold(0_u64, |sum, n| sum.saturating_add(bytes_of(n)));
        self.ctl.started(Totals {
            files: spec.names.len() as u64,
            bytes,
        });
        let mut incoming = Received::new();
        let mut plans = plans.into_iter();
        for (src, mut item, planned) in plans.by_ref() {
            if self.ctl.is_cancelled() {
                self.r.outcome = OpOutcome::Cancelled;
                self.tell_planned(&src, item, planned);
                break;
            }
            self.ctl.on_progress(0, &src);
            let halt = match planned {
                Ok(Some(mut node)) => {
                    let at = child(&from, &remote_bytes(&node.name));
                    self.receive(session, &at, &real, &mut node, &mut item, &mut incoming)
                        .err()
                }
                Ok(None) => None,
                Err(halt) => Some(halt),
            };
            // a disk that did not take it: nothing more is started
            if !self.settle(src, item, halt) || self.r.outcome != OpOutcome::Done {
                break;
            }
            if incoming.batch_is_full(1) && !incoming.flush_or_end(self.ctl, &mut self.r) {
                break;
            }
        }
        for (src, item, planned) in plans {
            self.tell_planned(&src, item, planned);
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
        self.absent(from, mark.path())
    }

    /// Look at the entry at `at` and all below it. `None`: it is left out.
    fn plan(
        &mut self,
        at: &[u8],
        name: OsString,
        depth: usize,
        item: &mut Item,
    ) -> Result<Option<Node>, Halt> {
        self.cancelled()?;
        let attrs = self.sftp.lstat(at, self.ctl.cancel_flag())?;
        self.plan_entry(at, name, &attrs, depth, item)
    }

    fn plan_entry(
        &mut self,
        at: &[u8],
        name: OsString,
        attrs: &Attrs,
        depth: usize,
        item: &mut Item,
    ) -> Result<Option<Node>, Halt> {
        self.count += 1;
        if self.count > entry_limit() {
            return Err(Halt::Full(many_msg()));
        }
        let what = match kind(attrs) {
            DIR => {
                if depth >= DEPTH {
                    return Err(Halt::Entry(too_deep_msg()));
                }
                if !self.plain_folder(at)? {
                    item.left.push(format!("{}: {}", linked_msg(), shown(at)));
                    return Ok(None);
                }
                What::Folder {
                    mode: attrs.mode.filter(|_| !self.windows),
                    mtime: attrs.times.map(|t| t.1),
                    inside: self.plan_folder(at, depth, item)?,
                }
            }
            FILE => What::File {
                size: attrs.size.ok_or_else(no_size)?,
                mode: attrs.mode.filter(|_| !self.windows),
                read: None,
            },
            LINK if cfg!(unix) => What::Link(self.sftp.readlink(at, self.ctl.cancel_flag())?),
            LINK => {
                item.left.push(crate::tr!(
                    "링크는 받지 않음: {}",
                    "A link is not received: {}",
                    shown(at)
                ));
                return Ok(None);
            }
            _ => {
                item.left.push(crate::tr!(
                    "특수 파일은 옮기지 않음: {}",
                    "Special files are not moved: {}",
                    shown(at)
                ));
                return Ok(None);
            }
        };
        Ok(Some(Node { name, what }))
    }

    fn plan_folder(&mut self, at: &[u8], depth: usize, item: &mut Item) -> Result<Vec<Node>, Halt> {
        // shown, so that a big tree does not look like nothing happening
        let path = PathBuf::from(os_from_bytes(at.to_vec()));
        self.ctl.on_progress(0, &path);
        self.cancelled()?;
        let left = entry_limit().saturating_sub(self.count);
        let (entries, cut) = self.sftp.read_dir_told(at, left, self.ctl.cancel_flag())?;
        match cut {
            None => {}
            Some(Cut::Many) => return Err(Halt::Full(many_msg())),
            Some(Cut::Time) => {
                return Err(Halt::Entry(crate::tr!(
                    "목록을 읽는 데 너무 오래 걸림",
                    "Listing the folder took too long"
                )));
            }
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
            if let Some(node) = self.plan_entry(&path, name, &entry.attrs, depth + 1, item)? {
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
        at: &[u8],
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
                // not asked about: overwriting would destroy what this job
                // has just received
                let ours = match id_of(&dest) {
                    Some(id) => self.placed.contains(&id),
                    None => self.placed_names.contains(&fold(&remote_bytes(&node.name))),
                };
                if ours {
                    return Err(Halt::Entry(same_name_msg()));
                }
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
        let stage = stage_in(real)?;
        let staged = stage.path().join(&node.name);
        let mut later = Later::default();
        // what fails here leaves nothing: the stage goes with it
        self.build(session, at, &staged, node, 0, &mut later)?;
        for (path, target) in later.links {
            make_link(&target, &path).map_err(|e| made(e, &path))?;
        }
        // a folder's rights and time last, the deepest first
        for (path, mode, mtime) in later.folders.into_iter().rev() {
            finish_folder(&path, mode, mtime)?;
        }
        #[cfg(windows)]
        self.keep_closed(&stage, &node.name, later.closed, later.unsure)?;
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
        if replace {
            let src = self.spec.src_dir.join(&node.name);
            self.r.tops.replaced.push(src);
        }
        self.placed.extend(id_of(&dest));
        self.placed_names.insert(fold(&remote_bytes(&name)));
        incoming.take_in(&dest, self.ctl);
        self.r.marks.note(&self.spec.dest_dir.join(&node.name));
        if self.spec.kind == JobKind::Move && item.failed.is_empty() {
            // the sources go only once the copy is on the disk
            if !incoming.flush_or_end(self.ctl, &mut self.r) {
                item.left.push(crate::tr!(
                    "받은 항목은 대상에 있지만 디스크에 다 써졌는지 몰라 원본을 지우지 않음: {}",
                    "Source kept: the item is at the destination but may not be on the disk yet: {}",
                    name.to_string_lossy()
                ));
            } else {
                self.cancelled()?;
                self.ctl.on_deleting(Some((
                    self.r.copied + self.r.partial + 1,
                    self.spec.names.len(),
                )));
                let gone = self.delete(at, node, item);
                self.ctl.on_deleting(None);
                gone?;
            }
        }
        Ok(())
    }

    /// Give what is [`closed`] on the server, and lies in `stage` now, rules
    /// that it keeps when it is put in its place. The stage lets nobody else
    /// in, so until then all of it is closed.
    #[cfg(windows)]
    fn keep_closed(
        &mut self,
        stage: &crate::transfer::LocalStage,
        name: &OsString,
        closed: Vec<PathBuf>,
        unsure: bool,
    ) -> Result<(), Halt> {
        let list = outermost(closed)
            .into_iter()
            .map(|p| p.strip_prefix(stage.path()).map(Path::to_path_buf).ok())
            .collect::<Option<Vec<_>>>()
            .filter(|_| !unsure);
        let told = crate::transfer::keep_private(list, name, stage, self.ctl.cancel_flag());
        self.cancelled()?;
        self.r.warnings.extend(told.map_err(Halt::Entry)?);
        Ok(())
    }

    /// Whether the folder at `at` is [`closed`] now that it was read; `None`
    /// when the server does not say.
    fn closed_now(&self, at: &[u8]) -> Result<Option<bool>, Halt> {
        match self.look(at) {
            Ok(Some(a)) if kind(&a) == DIR => Ok(Some(closed(a.mode, true))),
            Ok(_) | Err(Halt::Entry(_)) => Ok(None),
            Err(halt) => Err(halt),
        }
    }

    /// Make `node` at `path`, which is not there yet.
    fn build(
        &mut self,
        session: &RemoteSession,
        at: &[u8],
        path: &Path,
        node: &mut Node,
        depth: usize,
        later: &mut Later,
    ) -> Result<(), Halt> {
        self.cancelled()?;
        match &mut node.what {
            What::Folder {
                mode,
                mtime,
                inside,
            } => {
                make_folder(path, *mode).map_err(|e| made(e, path))?;
                later.folders.push((path.to_path_buf(), *mode, *mtime));
                for n in inside {
                    let below = path.join(&n.name);
                    let from = child(at, &remote_bytes(&n.name));
                    self.build(session, &from, &below, n, depth + 1, later)?;
                }
                // (a Windows server's modes are made up)
                if cfg!(windows) && !self.windows {
                    let now = if closed(*mode, true) {
                        Some(true)
                    } else {
                        self.closed_now(at)?
                    };
                    match now {
                        Some(true) => later.closed.push(path.to_path_buf()),
                        Some(false) => {}
                        None => later.unsure = true,
                    }
                }
            }
            What::Link(target) => later.links.push((path.to_path_buf(), target.clone())),
            What::File { mode, read, .. } => {
                let shut;
                (*read, shut) = self.fetch(session, at, path, *mode)?;
                if cfg!(windows) && shut {
                    later.closed.push(path.to_path_buf());
                }
                if depth > 0 {
                    self.ctl.on_file_done(path);
                }
            }
        }
        Ok(())
    }

    /// The file at `at` into the new file `path`; its (size, mtime) as it was
    /// opened, `None` when it changed while it was read; and whether it was
    /// [`closed`] at any time.
    fn fetch(
        &mut self,
        session: &RemoteSession,
        at: &[u8],
        path: &Path,
        mode: Option<u32>,
    ) -> Result<(Option<Opened>, bool), Halt> {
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
        let size = before.size.ok_or_else(no_size)?;
        let mut to = Counted {
            file: create_new(path, mode).map_err(|e| made(e, path))?,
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
        // a log that grows is still copied; one that got shorter is not
        let after = file.stat(self.ctl.cancel_flag()).map_err(read)?;
        if after.size.is_some_and(|n| n < size) {
            return Err(Halt::Entry(changed_msg()));
        }
        let shut = !self.windows
            && [mode, before.mode, after.mode]
                .into_iter()
                .any(|m| closed(m, false));
        if after.size != Some(size) || after.times.map(|t| t.1) != mtime {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            self.r.warnings.push(format!("{}: {name}", changed_msg()));
            return Ok((None, shut));
        }
        Ok((Some((size, mtime)), shut))
    }

    /// Delete on the server what was copied, one entry at a time, each only
    /// if it is still what was read. A folder that keeps something stays.
    fn delete(&mut self, at: &[u8], node: &Node, item: &mut Item) -> Result<(), Halt> {
        self.cancelled()?;
        let now = self.look(at)?;
        let gone = match &node.what {
            What::Folder { inside, .. } => {
                let plain = matches!(&now, Some(a) if kind(a) == DIR) && self.plain_folder(at)?;
                if plain {
                    for n in inside {
                        let below = child(at, &remote_bytes(&n.name));
                        self.delete(&below, n, item)?;
                    }
                    Some(self.sftp.rmdir(at, self.ctl.cancel_flag()))
                } else {
                    None
                }
            }
            What::File { read, .. } => {
                let same = matches!((&now, read), (Some(a), Some((size, mtime)))
                    if kind(a) == FILE && a.size == Some(*size)
                        // two times not told are not the same time
                        && mtime.is_some() && a.times.map(|t| t.1) == *mtime);
                same.then(|| self.sftp.remove(at, self.ctl.cancel_flag()))
            }
            What::Link(target) => {
                let same = matches!(&now, Some(a) if kind(a) == LINK)
                    && self
                        .sftp
                        .readlink(at, self.ctl.cancel_flag())
                        .is_ok_and(|t| t == *target);
                same.then(|| self.sftp.remove(at, self.ctl.cancel_flag()))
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
            shown(at)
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
