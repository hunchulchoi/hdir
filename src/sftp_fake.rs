//! A small SFTP server over pipes for tests: a tree held in memory, with
//! the shapes a real one has on Windows, refusals and a cut connection.

use std::collections::{BTreeMap, HashMap};
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::sftp::{Sftp, SftpError};

#[derive(Debug, Clone)]
pub enum Node {
    Dir,
    File(Vec<u8>),
    Link(&'static str),
    /// A fifo: opening one would hang a real server.
    Special,
    /// A Windows junction: `lstat` and listings show a plain folder.
    Junction(&'static str),
}

#[derive(Default)]
pub struct Tree {
    pub nodes: BTreeMap<String, Node>,
    /// Paths every request is refused for.
    pub denied: Vec<String>,
    /// The size a file says it has, when it is not its length.
    pub claimed: HashMap<String, u64>,
    /// End the connection at the next request.
    pub cut: bool,
    /// Every request, as (type, path).
    pub log: Vec<(u8, String)>,
    /// What was set, else [`MTIME`] and the mode of the kind.
    pub times: HashMap<String, u32>,
    pub modes: HashMap<String, u32>,
    pub no_posix_rename: bool,
    pub no_fsync: bool,
    /// Names a folder lists besides what it holds, each as a file.
    pub listed: HashMap<String, Vec<String>>,
    /// End the connection at this WRITE (the first is 0).
    pub cut_write: Option<usize>,
    /// Never answer a WRITE from this one on.
    pub hang_write: Option<usize>,
    /// Another program makes this file as the first handle is closed.
    pub appears: Option<String>,
    /// So long the server takes for each request.
    pub slow: std::time::Duration,
    /// `readlink` does not find this folder (its path is too long).
    pub too_long: Option<String>,
    /// Once this file is open, nothing about it is answered.
    pub silent: Option<String>,
    /// How many WRITEs have come.
    pub writes: usize,
    /// Names are found whatever their letter case (Windows).
    pub folds: bool,
    /// The server says no size of these.
    pub no_size: Vec<String>,
    /// These say their real size once they have been read from.
    pub grown: Vec<String>,
    /// End the connection, or stop answering, at this READ.
    pub cut_read: Option<usize>,
    pub hang_read: Option<usize>,
    pub no_setstat: bool,
    /// The next rename is not answered; the flag is set. With a text,
    /// somebody else's link to it stands at the new name instead.
    pub mute_rename: Option<(Arc<AtomicBool>, Option<&'static str>)>,
    pub reads: usize,
    /// The server says no times of these.
    pub no_times: Vec<String>,
    /// Windows' read-only files: not opened for writing, not removed.
    pub readonly: Vec<String>,
    /// The server has `copy-data`.
    pub copy_data: bool,
    /// Writes and copies into this file are refused, this many times, after
    /// half of the bytes have arrived.
    pub fail_writes: Option<(String, usize)>,
    /// End the connection half way through a write or copy into this file.
    pub cut_write_to: Option<String>,
    /// Another program saves this into the file as a new one is made.
    pub saves: Option<(String, &'static str)>,
    /// The same once the file has been read to its end.
    pub saves_after_read: Option<(String, &'static str)>,
    /// Another program removes this with the next REMOVE.
    pub removes_too: Option<String>,
    /// No REMOVE of a name with this in it is done.
    pub keeps: Option<&'static str>,
    /// Set at the first REMOVE.
    pub at_remove: Option<Arc<AtomicBool>>,
    /// No REMOVE is answered.
    pub hang_remove: bool,
    /// The rename to this name is done and not answered; the flag is set.
    pub quiet_rename_to: Option<(String, Arc<AtomicBool>)>,
    /// A plain rename to this name is refused.
    pub refuse_rename_to: Option<String>,
    /// The next rename is neither done nor answered; the flag is set.
    pub lose_rename: Option<Arc<AtomicBool>>,
}

pub const MTIME: u32 = 3000;

#[derive(Clone)]
pub struct FakeFs {
    pub tree: Arc<Mutex<Tree>>,
    /// What `realpath .` answers.
    pub home: &'static str,
    /// The most bytes of one READ answer.
    pub short: usize,
}

fn put_str(v: &mut Vec<u8>, s: &[u8]) {
    v.extend_from_slice(&(s.len() as u32).to_be_bytes());
    v.extend_from_slice(s);
}

struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn u32(&mut self) -> u32 {
        let (a, b) = self.0.split_at(4);
        self.0 = b;
        u32::from_be_bytes(a.try_into().unwrap())
    }
    fn u64(&mut self) -> u64 {
        u64::from(self.u32()) << 32 | u64::from(self.u32())
    }
    fn str(&mut self) -> &'a [u8] {
        let n = self.u32() as usize;
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        a
    }
}

/// Without `.`, `..` and doubled or trailing slashes.
fn normal(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

/// `path` with the folders above its last name followed.
fn through(tree: &Tree, path: &str) -> String {
    let mut at = String::new();
    let mut parts = path.split('/').filter(|p| !p.is_empty()).peekable();
    while let Some(part) = parts.next() {
        at = format!("{at}/{part}");
        if parts.peek().is_some() {
            at = target(tree, at);
        }
    }
    if at.is_empty() { "/".into() } else { at }
}

/// The name the server has for `at`, where case does not tell names apart.
fn folded(tree: &Tree, at: String) -> String {
    if !tree.folds || tree.nodes.contains_key(&at) {
        return at;
    }
    let want = at.to_lowercase();
    let found = tree.nodes.keys().find(|k| k.to_lowercase() == want);
    found.cloned().unwrap_or(at)
}

/// `at`, a link or junction in the last place followed.
fn target(tree: &Tree, mut at: String) -> String {
    for _ in 0..10 {
        let to = match tree.nodes.get(&at) {
            Some(Node::Link(to) | Node::Junction(to)) => to,
            _ => break,
        };
        at = if to.starts_with('/') {
            normal(to)
        } else {
            let dir = at.rsplit_once('/').map_or("", |(d, _)| d);
            normal(&format!("{dir}/{to}"))
        };
    }
    at
}

fn patch(tree: &mut Tree, path: &str, offset: usize, data: &[u8]) {
    if let Some(Node::File(d)) = tree.nodes.get_mut(path) {
        d.resize(d.len().max(offset + data.len()), 0);
        d[offset..offset + data.len()].copy_from_slice(data);
    }
}

/// Whether this write into `path` is one of [`Tree::fail_writes`].
fn refused(tree: &mut Tree, path: &str) -> bool {
    match &mut tree.fail_writes {
        Some((of, left)) if of == path && *left > 0 => {
            *left -= 1;
            true
        }
        _ => false,
    }
}

fn is_folder_link(tree: &Tree, at: &str) -> bool {
    matches!(
        tree.nodes.get(&target(tree, at.to_string())),
        Some(Node::Dir)
    )
}

impl FakeFs {
    fn windows(&self) -> bool {
        self.home.as_bytes().get(2) == Some(&b':')
    }

    pub fn node(&self, path: &str) -> Option<Node> {
        self.tree.lock().unwrap().nodes.get(path).cloned()
    }

    /// The bytes of the file at `path`.
    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        match self.node(path) {
            Some(Node::File(d)) => Some(d),
            _ => None,
        }
    }

    /// Every path the server holds.
    pub fn paths(&self) -> Vec<String> {
        self.tree.lock().unwrap().nodes.keys().cloned().collect()
    }

    /// `nodes`: full paths; the folders above each are made.
    pub fn new(home: &'static str, nodes: &[(&str, Node)]) -> FakeFs {
        let mut tree = Tree::default();
        tree.nodes.insert("/".into(), Node::Dir);
        for (path, node) in nodes {
            let mut at = String::new();
            for part in path.split('/').filter(|p| !p.is_empty()) {
                if !at.is_empty() {
                    tree.nodes.entry(at.clone()).or_insert(Node::Dir);
                }
                at = format!("{at}/{part}");
            }
            tree.nodes.insert(at, node.clone());
        }
        FakeFs {
            tree: Arc::new(Mutex::new(tree)),
            home,
            short: usize::MAX,
        }
    }

    /// The paths asked for with requests of `kind`.
    pub fn asked(&self, kind: u8) -> Vec<String> {
        let tree = self.tree.lock().unwrap();
        let of = tree.log.iter().filter(|(k, _)| *k == kind);
        of.map(|(_, p)| p.clone()).collect()
    }

    /// A new connection to this server.
    pub fn connect(&self) -> Result<Sftp, SftpError> {
        let (from_client, to_server) = std::io::pipe().unwrap();
        let (from_server, to_client) = std::io::pipe().unwrap();
        let fs = self.clone();
        std::thread::spawn(move || fs.serve(from_client, to_client));
        Sftp::over(
            from_server,
            to_server,
            Box::new(|| {}),
            Duration::from_secs(60),
        )
    }

    fn serve(&self, mut from: PipeReader, mut to: PipeWriter) {
        let mut handles: HashMap<String, (String, bool)> = HashMap::new();
        let mut next = 0;
        loop {
            let mut len = [0; 4];
            if from.read_exact(&mut len).is_err() {
                return;
            }
            let mut packet = vec![0; u32::from_be_bytes(len) as usize];
            if from.read_exact(&mut packet).is_err() {
                return;
            }
            let kind = packet[0];
            let mut b = Body(&packet[1..]);
            let reply = if kind == 1 {
                let mut v = vec![2];
                v.extend_from_slice(&3u32.to_be_bytes());
                let tree = self.tree.lock().unwrap();
                for (name, off) in [
                    ("copy-data", !tree.copy_data),
                    ("posix-rename@openssh.com", tree.no_posix_rename),
                    ("fsync@openssh.com", tree.no_fsync),
                ] {
                    if !off {
                        put_str(&mut v, name.as_bytes());
                        put_str(&mut v, b"1");
                    }
                }
                v
            } else {
                let id = b.u32();
                let mut tree = self.tree.lock().unwrap();
                if tree.cut {
                    return;
                }
                if kind == 6 {
                    let n = tree.writes;
                    tree.writes += 1;
                    if tree.cut_write.is_some_and(|at| n >= at) {
                        tree.cut = true;
                        return;
                    }
                    if tree.hang_write.is_some_and(|at| n >= at) {
                        continue;
                    }
                }
                if kind == 5 {
                    let n = tree.reads;
                    tree.reads += 1;
                    if tree.cut_read.is_some_and(|at| n >= at) {
                        tree.cut = true;
                        return;
                    }
                    if tree.hang_read.is_some_and(|at| n >= at) {
                        continue;
                    }
                }
                let slow = tree.slow;
                drop(tree);
                std::thread::sleep(slow);
                self.answer(kind, id, b, &mut handles, &mut next)
            };
            if self.tree.lock().unwrap().cut {
                return;
            }
            let mut framed = Vec::new();
            put_str(&mut framed, &reply);
            // an empty answer: none is sent
            if reply.is_empty() {
                continue;
            }
            if to.write_all(&framed).is_err() {
                return;
            }
        }
    }

    fn answer(
        &self,
        kind: u8,
        id: u32,
        mut b: Body,
        handles: &mut HashMap<String, (String, bool)>,
        next: &mut u32,
    ) -> Vec<u8> {
        let head = |kind: u8| {
            let mut v = vec![kind];
            v.extend_from_slice(&id.to_be_bytes());
            v
        };
        let status = |code: u32| {
            let mut v = head(101);
            v.extend_from_slice(&code.to_be_bytes());
            put_str(&mut v, format!("status {code}").as_bytes());
            put_str(&mut v, b"");
            v
        };
        let mut arg = String::from_utf8_lossy(b.str()).into_owned();
        // an extension is told by its name; its own words follow
        let mut extension = String::new();
        if kind == 200 {
            extension = std::mem::take(&mut arg);
            arg = String::from_utf8_lossy(b.str()).into_owned();
        }
        let by_handle = matches!(kind, 4 | 5 | 6 | 8 | 10 | 12)
            || extension.starts_with("fsync")
            || extension == "copy-data";
        let path = match by_handle {
            true => match handles.get(&arg) {
                Some((path, _)) => path.clone(),
                None => return status(4),
            },
            false => arg.clone(),
        };
        let mut tree = self.tree.lock().unwrap();
        tree.log.push((kind, path.clone()));
        if tree.denied.contains(&path) {
            return status(3);
        }
        if by_handle && tree.silent.as_ref() == Some(&path) {
            return Vec::new();
        }
        let dotted = if path == "." {
            self.home.to_string()
        } else {
            folded(&tree, through(&tree, &normal(&path)))
        };
        let follow = target;
        let attrs = |tree: &Tree, at: &str| -> Option<Vec<u8>> {
            let node = tree.nodes.get(at)?;
            let (mode, len): (u32, u64) = match node {
                Node::Dir | Node::Junction(_) => (0o040755, 0),
                Node::File(d) => (0o100644, d.len() as u64),
                Node::Link(t) => (0o120777, t.len() as u64),
                Node::Special => (0o010644, 0),
            };
            let size = tree.claimed.get(at).copied().unwrap_or(len);
            let mode = tree
                .modes
                .get(at)
                .map_or(mode, |m| mode & 0o170000 | m & 0o7777);
            let mtime = tree.times.get(at).copied().unwrap_or(MTIME);
            let sized = !tree.no_size.iter().any(|p| p == at);
            let timed = !tree.no_times.iter().any(|p| p == at);
            let flags: u32 = 0x0f & if sized { !0 } else { !1 } & if timed { !0 } else { !8 };
            let mut v = flags.to_be_bytes().to_vec();
            if sized {
                v.extend_from_slice(&size.to_be_bytes());
            }
            for n in [1000, 1001, mode] {
                v.extend_from_slice(&n.to_be_bytes());
            }
            for n in [2000, mtime].iter().filter(|_| timed) {
                v.extend_from_slice(&n.to_be_bytes());
            }
            Some(v)
        };
        let names = |list: Vec<(String, Vec<u8>)>| {
            let mut v = head(104);
            v.extend_from_slice(&(list.len() as u32).to_be_bytes());
            for (name, attrs) in list {
                put_str(&mut v, name.as_bytes());
                put_str(&mut v, b"");
                v.extend_from_slice(&attrs);
            }
            v
        };
        let mut give_handle = |path: String| {
            *next += 1;
            let h = format!("h{next}");
            handles.insert(h.clone(), (path, false));
            let mut v = head(102);
            put_str(&mut v, h.as_bytes());
            v
        };
        let parent_is_dir = |tree: &Tree, at: &str| {
            let up = at.rsplit_once('/').map_or("", |(d, _)| d);
            let up = if up.is_empty() { "/" } else { up };
            matches!(
                tree.nodes.get(&target(tree, up.to_string())),
                Some(Node::Dir)
            )
        };
        match kind {
            // realpath
            16 => {
                // (Windows follows neither links nor junctions here)
                let real = match self.windows() {
                    true => dotted,
                    false => follow(&tree, dotted),
                };
                names(vec![(real, 0_u32.to_be_bytes().to_vec())])
            }
            // lstat, stat, fstat
            7 | 17 | 8 => {
                let at = if kind == 7 {
                    dotted
                } else {
                    follow(&tree, dotted)
                };
                match attrs(&tree, &at) {
                    Some(a) => [head(105), a].concat(),
                    None => status(2),
                }
            }
            // readlink
            19 if tree.too_long.as_ref() == Some(&dotted) => status(2),
            19 => match tree.nodes.get(&dotted) {
                Some(Node::Link(t)) => {
                    names(vec![((*t).to_string(), 0_u32.to_be_bytes().to_vec())])
                }
                Some(Node::Junction(_)) => status(5),
                None => status(2),
                // OpenSSH: a plain folder is a plain failure on Windows only
                _ => status(if self.windows() { 4 } else { 5 }),
            },
            // open
            3 => {
                let flags = b.u32();
                let mode = (b.u32() & 4 != 0).then(|| b.u32());
                let (create, excl) = (flags & 8 != 0, flags & 0x20 != 0);
                let mut at = dotted;
                if create && self.windows() {
                    let (dir, name) = at.rsplit_once('/').unwrap_or(("", &at));
                    // Windows says it did, and makes another file
                    if let Some((file, _)) = name.split_once(':')
                        && !(name.len() == 2 && dir.is_empty())
                    {
                        let file = format!("{dir}/{file}");
                        tree.nodes.insert(file, Node::File(Vec::new()));
                        return give_handle(String::from("hidden stream"));
                    }
                    at = at.trim_end_matches(['.', ' ']).to_string();
                }
                if flags & 2 != 0 && tree.readonly.contains(&at) {
                    return status(3);
                }
                match tree.nodes.get(&at) {
                    Some(_) if create && excl => status(4),
                    Some(_) => match tree.nodes.get(&follow(&tree, at.clone())) {
                        Some(Node::File(_)) => give_handle(follow(&tree, at)),
                        _ => status(4),
                    },
                    None if create && parent_is_dir(&tree, &at) => {
                        if let Some(mode) = mode {
                            tree.modes.insert(at.clone(), mode);
                        }
                        tree.nodes.insert(at.clone(), Node::File(Vec::new()));
                        if let Some((path, text)) = tree.saves.take() {
                            tree.times.insert(path.clone(), MTIME + 1);
                            tree.nodes.insert(path, Node::File(text.into()));
                        }
                        give_handle(at)
                    }
                    None => status(2),
                }
            }
            // opendir
            11 => {
                let at = follow(&tree, dotted);
                match tree.nodes.get(&at) {
                    Some(Node::Dir) => give_handle(at),
                    Some(Node::Junction(_)) => status(4),
                    Some(_) => status(4),
                    None => status(2),
                }
            }
            // readdir: all at once, then the end
            12 => {
                let Some((_, done)) = handles.get_mut(&arg) else {
                    return status(4);
                };
                if std::mem::replace(done, true) {
                    return status(1);
                }
                let prefix = if path == "/" {
                    "/".into()
                } else {
                    format!("{path}/")
                };
                let mut list = vec![(".".to_string(), attrs(&tree, &path).unwrap())];
                for at in tree.nodes.keys() {
                    if let Some(name) = at.strip_prefix(&prefix)
                        && !name.is_empty()
                        && !name.contains('/')
                    {
                        list.push((name.to_string(), attrs(&tree, at).unwrap()));
                    }
                }
                for name in tree.listed.get(&path).into_iter().flatten() {
                    let file = tree.nodes.iter().find(|(_, n)| matches!(n, Node::File(_)));
                    let like = file.and_then(|(p, _)| attrs(&tree, p));
                    list.push((name.clone(), like.unwrap_or_else(|| vec![0; 4])));
                }
                names(list)
            }
            // read
            5 => {
                let offset = usize::try_from(b.u64()).unwrap_or(usize::MAX);
                let len = b.u32() as usize;
                if tree.grown.contains(&path) {
                    tree.claimed.remove(&path);
                }
                match tree.nodes.get(&path) {
                    Some(Node::File(d)) if offset < d.len() => {
                        let n = len.min(self.short).min(d.len() - offset);
                        let mut v = head(103);
                        put_str(&mut v, &d[offset..offset + n]);
                        let ended = offset + n == d.len();
                        if ended && tree.saves_after_read.as_ref().is_some_and(|s| s.0 == path) {
                            let (_, text) = tree.saves_after_read.take().unwrap();
                            tree.times.insert(path.clone(), MTIME + 1);
                            tree.nodes.insert(path, Node::File(text.into()));
                        }
                        v
                    }
                    Some(Node::File(_)) => status(1),
                    _ => status(4),
                }
            }
            4 => {
                handles.remove(&arg);
                if let Some(path) = tree.appears.take() {
                    tree.nodes.insert(path, Node::File(b"theirs".to_vec()));
                }
                status(0)
            }
            // write
            6 => {
                let offset = usize::try_from(b.u64()).unwrap_or(usize::MAX);
                let data = b.str();
                if tree.cut_write_to.as_deref() == Some(path.as_str()) {
                    tree.cut_write_to = None;
                    patch(&mut tree, &path, offset, &data[..data.len() / 2]);
                    tree.cut = true;
                    return Vec::new();
                }
                if refused(&mut tree, &path) {
                    patch(&mut tree, &path, offset, &data[..data.len() / 2]);
                    return status(4);
                }
                match tree.nodes.get_mut(&path) {
                    Some(Node::File(d)) => {
                        d.resize(d.len().max(offset + data.len()), 0);
                        d[offset..offset + data.len()].copy_from_slice(data);
                        status(0)
                    }
                    _ if path == "hidden stream" => status(0),
                    _ => status(4),
                }
            }
            // setstat, fsetstat
            9 | 10 if tree.no_setstat => status(3),
            9 | 10 => {
                let at = if kind == 9 { dotted } else { path };
                let flags = b.u32();
                if flags & 1 != 0 {
                    let size = usize::try_from(b.u64()).unwrap_or(usize::MAX);
                    if let Some(Node::File(d)) = tree.nodes.get_mut(&at) {
                        d.resize(size, 0);
                    }
                }
                if flags & 4 != 0 {
                    let mode = b.u32();
                    tree.modes.insert(at.clone(), mode);
                }
                if flags & 8 != 0 {
                    let _atime = b.u32();
                    let mtime = b.u32();
                    tree.times.insert(at, mtime);
                }
                status(0)
            }
            // remove
            13 if tree.hang_remove => Vec::new(),
            13 => match tree.nodes.get(&dotted) {
                _ if tree.readonly.contains(&dotted) => status(3),
                _ if tree.keeps.is_some_and(|k| dotted.contains(k)) => status(4),
                Some(Node::Dir) => status(4),
                // Windows removes a link to a folder as a folder
                Some(Node::Link(_)) if self.windows() && is_folder_link(&tree, &dotted) => {
                    status(4)
                }
                Some(_) => {
                    if let Some(flag) = &tree.at_remove {
                        flag.store(true, Ordering::SeqCst);
                    }
                    tree.nodes.remove(&dotted);
                    if let Some(path) = tree.removes_too.take() {
                        tree.nodes.remove(&path);
                    }
                    status(0)
                }
                None => status(2),
            },
            // mkdir
            14 => {
                if tree.nodes.contains_key(&dotted) {
                    status(4)
                } else if !parent_is_dir(&tree, &dotted) {
                    status(2)
                } else {
                    tree.nodes.insert(dotted, Node::Dir);
                    status(0)
                }
            }
            // rmdir: a link or a junction goes alone
            15 => match tree.nodes.get(&dotted) {
                Some(Node::Dir) => {
                    let below = format!("{dotted}/");
                    if tree.nodes.keys().any(|k| k.starts_with(&below)) {
                        status(4)
                    } else {
                        tree.nodes.remove(&dotted);
                        status(0)
                    }
                }
                Some(Node::Junction(_)) => {
                    tree.nodes.remove(&dotted);
                    status(0)
                }
                Some(Node::Link(_)) if self.windows() && is_folder_link(&tree, &dotted) => {
                    tree.nodes.remove(&dotted);
                    status(0)
                }
                Some(_) => status(4),
                None => status(2),
            },
            // rename, posix-rename
            18 | 200 if kind == 18 || extension.starts_with("posix-rename") => {
                let to = String::from_utf8_lossy(b.str()).into_owned();
                let to = through(&tree, &normal(&to));
                if let Some(flag) = tree.lose_rename.take() {
                    flag.store(true, Ordering::SeqCst);
                    return Vec::new();
                }
                if kind == 18 && tree.nodes.contains_key(&folded(&tree, to.clone())) {
                    return status(4);
                }
                if kind == 18 && tree.refuse_rename_to.as_ref() == Some(&to) {
                    return status(4);
                }
                let folder =
                    |at: &String| matches!(tree.nodes.get(at), Some(Node::Dir | Node::Junction(_)));
                let taken = folded(&tree, to.clone());
                if folder(&taken) && !(self.windows() && folder(&dotted)) {
                    return status(4);
                }
                // Windows' OpenSSH removes an empty folder at the new name
                // first, also when that is the very folder to be renamed
                let inside = format!("{taken}/");
                if folder(&taken) && !tree.nodes.keys().any(|k| k.starts_with(&inside)) {
                    tree.nodes.remove(&taken);
                } else if folder(&taken) && taken != dotted {
                    return status(4);
                }
                let Some(node) = tree.nodes.remove(&dotted) else {
                    return status(2);
                };
                let inside = format!("{dotted}/");
                let moved: Vec<String> = tree.nodes.keys().cloned().collect();
                for old in moved.iter().filter(|k| k.starts_with(&inside)) {
                    let node = tree.nodes.remove(old).unwrap();
                    let new = format!("{to}/{}", &old[inside.len()..]);
                    tree.nodes.insert(new, node);
                }
                let quiet = tree.quiet_rename_to.as_ref().is_some_and(|q| q.0 == to);
                let muted = match tree.quiet_rename_to.take() {
                    Some((_, flag)) if quiet => Some((flag, None)),
                    other => {
                        tree.quiet_rename_to = other;
                        tree.mute_rename.take()
                    }
                };
                if let Some((flag, Some(theirs))) = &muted {
                    tree.nodes.insert(to, Node::Link(theirs));
                    flag.store(true, Ordering::SeqCst);
                    return Vec::new();
                }
                if let Some(m) = tree.modes.remove(&dotted) {
                    tree.modes.insert(to.clone(), m);
                }
                if let Some(m) = tree.times.remove(&dotted) {
                    tree.times.insert(to.clone(), m);
                }
                tree.nodes.insert(to, node);
                match muted {
                    Some((flag, _)) => {
                        flag.store(true, Ordering::SeqCst);
                        Vec::new()
                    }
                    None => status(0),
                }
            }
            // symlink, in OpenSSH's order: the target, then the link
            20 => {
                let link = String::from_utf8_lossy(b.str()).into_owned();
                let link = through(&tree, &normal(&link));
                if tree.nodes.contains_key(&link) {
                    return status(4);
                }
                let to: &'static str = arg.leak();
                tree.nodes.insert(link, Node::Link(to));
                status(0)
            }
            200 if extension.starts_with("fsync") => status(0),
            200 if extension == "copy-data" => {
                let from = usize::try_from(b.u64()).unwrap_or(usize::MAX);
                let len = usize::try_from(b.u64()).unwrap_or(usize::MAX);
                let to = String::from_utf8_lossy(b.str()).into_owned();
                let to_at = usize::try_from(b.u64()).unwrap_or(usize::MAX);
                let Some((to, _)) = handles.get(&to) else {
                    return status(4);
                };
                let to = to.clone();
                let Some(Node::File(d)) = tree.nodes.get(&path) else {
                    return status(4);
                };
                let rest = &d[from.min(d.len())..];
                let data = rest[..if len == 0 {
                    rest.len()
                } else {
                    len.min(rest.len())
                }]
                    .to_vec();
                if tree.cut_write_to.as_deref() == Some(to.as_str()) {
                    tree.cut_write_to = None;
                    patch(&mut tree, &to, to_at, &data[..data.len() / 2]);
                    tree.cut = true;
                    return Vec::new();
                }
                if refused(&mut tree, &to) {
                    patch(&mut tree, &to, to_at, &data[..data.len() / 2]);
                    return status(4);
                }
                patch(&mut tree, &to, to_at, &data);
                status(0)
            }
            _ => status(8),
        }
    }
}
