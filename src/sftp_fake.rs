//! A small SFTP server over pipes for tests: a tree held in memory, with
//! the shapes a real one has on Windows, refusals and a cut connection.

use std::collections::{BTreeMap, HashMap};
use std::io::{PipeReader, PipeWriter, Read, Write};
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
}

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

impl FakeFs {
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
                v
            } else {
                let id = b.u32();
                if self.tree.lock().unwrap().cut {
                    return;
                }
                self.answer(kind, id, b, &mut handles, &mut next)
            };
            let mut framed = Vec::new();
            put_str(&mut framed, &reply);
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
        let arg = String::from_utf8_lossy(b.str()).into_owned();
        let path = match kind {
            4 | 5 | 8 | 12 => match handles.get(&arg) {
                Some((path, _)) => path.clone(),
                None => return status(4),
            },
            _ => arg.clone(),
        };
        let mut tree = self.tree.lock().unwrap();
        tree.log.push((kind, path.clone()));
        if tree.denied.contains(&path) {
            return status(3);
        }
        let dotted = if path == "." {
            self.home.to_string()
        } else {
            normal(&path)
        };
        // a link in the last place, followed
        let follow = |tree: &Tree, mut at: String| {
            for _ in 0..10 {
                let Some(Node::Link(to)) = tree.nodes.get(&at) else {
                    break;
                };
                at = if to.starts_with('/') {
                    normal(to)
                } else {
                    let dir = at.rsplit_once('/').map_or("", |(d, _)| d);
                    normal(&format!("{dir}/{to}"))
                };
            }
            at
        };
        let attrs = |tree: &Tree, at: &str| -> Option<Vec<u8>> {
            let node = tree.nodes.get(at)?;
            let (mode, len): (u32, u64) = match node {
                Node::Dir => (0o040755, 0),
                Node::File(d) => (0o100644, d.len() as u64),
                Node::Link(t) => (0o120777, t.len() as u64),
                Node::Special => (0o010644, 0),
            };
            let size = tree.claimed.get(at).copied().unwrap_or(len);
            let mut v = 0x0f_u32.to_be_bytes().to_vec();
            v.extend_from_slice(&size.to_be_bytes());
            for n in [1000, 1001, mode, 2000, 3000_u32] {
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
        match kind {
            // realpath
            16 => names(vec![(follow(&tree, dotted), 0_u32.to_be_bytes().to_vec())]),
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
            19 => match tree.nodes.get(&dotted) {
                Some(Node::Link(t)) => {
                    names(vec![((*t).to_string(), 0_u32.to_be_bytes().to_vec())])
                }
                _ => status(4),
            },
            // open
            3 => match tree.nodes.get(&follow(&tree, dotted.clone())) {
                Some(Node::File(_)) => give_handle(follow(&tree, dotted)),
                Some(_) => status(4),
                None => status(2),
            },
            // opendir
            11 => {
                let at = follow(&tree, dotted);
                match tree.nodes.get(&at) {
                    Some(Node::Dir) => give_handle(at),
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
                names(list)
            }
            // read
            5 => {
                let offset = usize::try_from(b.u64()).unwrap_or(usize::MAX);
                let len = b.u32() as usize;
                match tree.nodes.get(&path) {
                    Some(Node::File(d)) if offset < d.len() => {
                        let n = len.min(self.short).min(d.len() - offset);
                        let mut v = head(103);
                        put_str(&mut v, &d[offset..offset + n]);
                        v
                    }
                    Some(Node::File(_)) => status(1),
                    _ => status(4),
                }
            }
            4 => {
                handles.remove(&arg);
                status(0)
            }
            _ => status(8),
        }
    }
}
