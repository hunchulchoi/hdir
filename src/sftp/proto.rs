//! SFTP version 3 on the wire (draft-ietf-secsh-filexfer-02, and OpenSSH's
//! PROTOCOL file for the extensions). No IO but reading one packet: requests
//! to bytes, one packet to an answer. Nothing a server sends is trusted.

use std::io::{self, Read};

/// The longest packet taken from a server (after its length): 256 KiB of
/// data and what goes around it.
pub const MAX_PACKET: usize = 256 * 1024 + 1024;
/// The longest handle a server may give (the draft's limit).
const MAX_HANDLE: usize = 256;

pub const POSIX_RENAME: &str = "posix-rename@openssh.com";
pub const FSYNC: &str = "fsync@openssh.com";
pub const LIMITS: &str = "limits@openssh.com";
pub const STATVFS: &str = "statvfs@openssh.com";
pub const COPY_DATA: &str = "copy-data";

/// Status codes the client tells apart.
pub const OK: u32 = 0;
pub const EOF: u32 = 1;
pub const FAILURE: u32 = 4;
pub const BAD_MESSAGE: u32 = 5;

/// A packet that is not what the protocol says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadPacket;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenFlags {
    pub read: bool,
    pub write: bool,
    pub create: bool,
    pub excl: bool,
    pub trunc: bool,
}

/// What a server says of a file, or what it is to set. Times are unsigned
/// seconds (to 2106).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Attrs {
    pub size: Option<u64>,
    pub uid_gid: Option<(u32, u32)>,
    pub mode: Option<u32>,
    /// (atime, mtime)
    pub times: Option<(u32, u32)>,
}

const ATTR_SIZE: u32 = 1;
const ATTR_UIDGID: u32 = 2;
const ATTR_MODE: u32 = 4;
const ATTR_TIMES: u32 = 8;
const ATTR_EXTENDED: u32 = 0x8000_0000;

/// One name of a listing: bytes, as the server has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: Vec<u8>,
    pub attrs: Attrs,
}

#[derive(Debug, Clone, Copy)]
pub enum Request<'a> {
    Open {
        path: &'a [u8],
        flags: OpenFlags,
        mode: Option<u32>,
    },
    Close {
        handle: &'a [u8],
    },
    Read {
        handle: &'a [u8],
        offset: u64,
        len: u32,
    },
    Write {
        handle: &'a [u8],
        offset: u64,
        data: &'a [u8],
    },
    Lstat {
        path: &'a [u8],
    },
    Fstat {
        handle: &'a [u8],
    },
    Setstat {
        path: &'a [u8],
        attrs: Attrs,
    },
    Fsetstat {
        handle: &'a [u8],
        attrs: Attrs,
    },
    Opendir {
        path: &'a [u8],
    },
    Readdir {
        handle: &'a [u8],
    },
    Remove {
        path: &'a [u8],
    },
    Mkdir {
        path: &'a [u8],
        mode: Option<u32>,
    },
    Rmdir {
        path: &'a [u8],
    },
    Realpath {
        path: &'a [u8],
    },
    Stat {
        path: &'a [u8],
    },
    Rename {
        from: &'a [u8],
        to: &'a [u8],
    },
    Readlink {
        path: &'a [u8],
    },
    /// Make `link` point at `target`.
    Symlink {
        target: &'a [u8],
        link: &'a [u8],
    },
    PosixRename {
        from: &'a [u8],
        to: &'a [u8],
    },
    Fsync {
        handle: &'a [u8],
    },
    Limits,
    Statvfs {
        path: &'a [u8],
    },
    /// `len` 0: to the end of the file.
    CopyData {
        from: &'a [u8],
        from_offset: u64,
        len: u64,
        to: &'a [u8],
        to_offset: u64,
    },
}

impl Request<'_> {
    /// The extension a server must have announced for this request.
    pub fn extension(&self) -> Option<&'static str> {
        match self {
            Request::PosixRename { .. } => Some(POSIX_RENAME),
            Request::Fsync { .. } => Some(FSYNC),
            Request::Limits => Some(LIMITS),
            Request::Statvfs { .. } => Some(STATVFS),
            Request::CopyData { .. } => Some(COPY_DATA),
            _ => None,
        }
    }

    /// Whether it changes something on the server, so that a missing answer
    /// leaves open what is there now.
    pub fn changes(&self) -> bool {
        use Request as R;
        match self {
            R::Open { flags, .. } => flags.create || flags.trunc,
            R::Write { .. }
            | R::Setstat { .. }
            | R::Fsetstat { .. }
            | R::Remove { .. }
            | R::Mkdir { .. }
            | R::Rmdir { .. }
            | R::Rename { .. }
            | R::Symlink { .. }
            | R::PosixRename { .. }
            | R::CopyData { .. } => true,
            R::Close { .. }
            | R::Read { .. }
            | R::Lstat { .. }
            | R::Fstat { .. }
            | R::Opendir { .. }
            | R::Readdir { .. }
            | R::Realpath { .. }
            | R::Stat { .. }
            | R::Readlink { .. }
            | R::Fsync { .. }
            | R::Limits
            | R::Statvfs { .. } => false,
        }
    }

    /// Whether the answer is a handle, which then has to be closed.
    pub fn opens(&self) -> bool {
        matches!(self, Request::Open { .. } | Request::Opendir { .. })
    }
}

fn put_u32(v: &mut Vec<u8>, n: u32) {
    v.extend_from_slice(&n.to_be_bytes());
}

fn put_u64(v: &mut Vec<u8>, n: u64) {
    v.extend_from_slice(&n.to_be_bytes());
}

fn put_str(v: &mut Vec<u8>, s: &[u8]) {
    // a longer string makes a packet that is refused before it is sent
    put_u32(v, u32::try_from(s.len()).unwrap_or(u32::MAX));
    v.extend_from_slice(s);
}

fn put_attrs(v: &mut Vec<u8>, a: &Attrs) {
    let flag = |set: bool, bit| if set { bit } else { 0 };
    put_u32(
        v,
        flag(a.size.is_some(), ATTR_SIZE)
            | flag(a.uid_gid.is_some(), ATTR_UIDGID)
            | flag(a.mode.is_some(), ATTR_MODE)
            | flag(a.times.is_some(), ATTR_TIMES),
    );
    if let Some(size) = a.size {
        put_u64(v, size);
    }
    if let Some((uid, gid)) = a.uid_gid {
        put_u32(v, uid);
        put_u32(v, gid);
    }
    if let Some(mode) = a.mode {
        put_u32(v, mode);
    }
    if let Some((atime, mtime)) = a.times {
        put_u32(v, atime);
        put_u32(v, mtime);
    }
}

fn mode_attrs(mode: Option<u32>) -> Attrs {
    Attrs {
        mode,
        ..Attrs::default()
    }
}

/// A whole packet, its length included.
fn framed(body: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut v = vec![0; 4];
    body(&mut v);
    let len = u32::try_from(v.len() - 4).unwrap_or(u32::MAX);
    v[..4].copy_from_slice(&len.to_be_bytes());
    v
}

/// The first packet of a connection.
pub fn encode_init() -> Vec<u8> {
    framed(|v| {
        v.push(1);
        put_u32(v, 3);
    })
}

/// The packet of one request.
pub fn encode(id: u32, request: &Request) -> Vec<u8> {
    use Request as R;
    framed(|v| {
        let kind = match request {
            R::Open { .. } => 3,
            R::Close { .. } => 4,
            R::Read { .. } => 5,
            R::Write { .. } => 6,
            R::Lstat { .. } => 7,
            R::Fstat { .. } => 8,
            R::Setstat { .. } => 9,
            R::Fsetstat { .. } => 10,
            R::Opendir { .. } => 11,
            R::Readdir { .. } => 12,
            R::Remove { .. } => 13,
            R::Mkdir { .. } => 14,
            R::Rmdir { .. } => 15,
            R::Realpath { .. } => 16,
            R::Stat { .. } => 17,
            R::Rename { .. } => 18,
            R::Readlink { .. } => 19,
            R::Symlink { .. } => 20,
            R::PosixRename { .. }
            | R::Fsync { .. }
            | R::Limits
            | R::Statvfs { .. }
            | R::CopyData { .. } => 200,
        };
        v.push(kind);
        put_u32(v, id);
        if let Some(name) = request.extension() {
            put_str(v, name.as_bytes());
        }
        match *request {
            R::Open { path, flags, mode } => {
                put_str(v, path);
                let flag = |set: bool, bit| if set { bit } else { 0 };
                put_u32(
                    v,
                    flag(flags.read, 0x01)
                        | flag(flags.write, 0x02)
                        | flag(flags.create, 0x08)
                        | flag(flags.trunc, 0x10)
                        | flag(flags.excl, 0x20),
                );
                put_attrs(v, &mode_attrs(mode));
            }
            R::Read {
                handle,
                offset,
                len,
            } => {
                put_str(v, handle);
                put_u64(v, offset);
                put_u32(v, len);
            }
            R::Write {
                handle,
                offset,
                data,
            } => {
                put_str(v, handle);
                put_u64(v, offset);
                put_str(v, data);
            }
            R::Close { handle: s }
            | R::Fstat { handle: s }
            | R::Readdir { handle: s }
            | R::Fsync { handle: s }
            | R::Lstat { path: s }
            | R::Opendir { path: s }
            | R::Remove { path: s }
            | R::Rmdir { path: s }
            | R::Realpath { path: s }
            | R::Stat { path: s }
            | R::Readlink { path: s }
            | R::Statvfs { path: s } => put_str(v, s),
            R::Setstat { path: s, attrs } | R::Fsetstat { handle: s, attrs } => {
                put_str(v, s);
                put_attrs(v, &attrs);
            }
            R::Mkdir { path, mode } => {
                put_str(v, path);
                put_attrs(v, &mode_attrs(mode));
            }
            // OpenSSH reads the target first (its PROTOCOL file, 4.1), which
            // is the draft's order turned round
            R::Symlink { target, link } => {
                put_str(v, target);
                put_str(v, link);
            }
            R::Rename { from, to } | R::PosixRename { from, to } => {
                put_str(v, from);
                put_str(v, to);
            }
            R::Limits => {}
            R::CopyData {
                from,
                from_offset,
                len,
                to,
                to_offset,
            } => {
                put_str(v, from);
                put_u64(v, from_offset);
                put_u64(v, len);
                put_str(v, to);
                put_u64(v, to_offset);
            }
        }
    })
}

/// What a server answered to one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Status { code: u32, message: Vec<u8> },
    Handle(Vec<u8>),
    Data(Vec<u8>),
    Name(Vec<Entry>),
    Attrs(Attrs),
    Extended(Vec<u8>),
}

/// The bytes of a packet not read yet.
struct Body<'a>(&'a [u8]);

impl<'a> Body<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], BadPacket> {
        let (head, rest) = self.0.split_at_checked(n).ok_or(BadPacket)?;
        self.0 = rest;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, BadPacket> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, BadPacket> {
        let b = self.take(4)?.try_into().map_err(|_| BadPacket)?;
        Ok(u32::from_be_bytes(b))
    }

    fn u64(&mut self) -> Result<u64, BadPacket> {
        let b = self.take(8)?.try_into().map_err(|_| BadPacket)?;
        Ok(u64::from_be_bytes(b))
    }

    fn str(&mut self) -> Result<&'a [u8], BadPacket> {
        let n = self.u32()?;
        self.take(usize::try_from(n).map_err(|_| BadPacket)?)
    }

    fn attrs(&mut self) -> Result<Attrs, BadPacket> {
        let flags = self.u32()?;
        // an unknown field cannot be stepped over
        if flags & !(ATTR_SIZE | ATTR_UIDGID | ATTR_MODE | ATTR_TIMES | ATTR_EXTENDED) != 0 {
            return Err(BadPacket);
        }
        let mut a = Attrs::default();
        if flags & ATTR_SIZE != 0 {
            a.size = Some(self.u64()?);
        }
        if flags & ATTR_UIDGID != 0 {
            a.uid_gid = Some((self.u32()?, self.u32()?));
        }
        if flags & ATTR_MODE != 0 {
            a.mode = Some(self.u32()?);
        }
        if flags & ATTR_TIMES != 0 {
            a.times = Some((self.u32()?, self.u32()?));
        }
        if flags & ATTR_EXTENDED != 0 {
            // each pair takes bytes, so a false count ends at the first miss
            for _ in 0..self.u32()? {
                self.str()?;
                self.str()?;
            }
        }
        Ok(a)
    }

    fn names(&mut self) -> Result<Vec<Entry>, BadPacket> {
        let count = self.u32()?;
        // nothing is reserved by the count, it is the server's word only
        let mut list = Vec::new();
        for _ in 0..count {
            let name = self.str()?.to_vec();
            self.str()?; // the `ls -l` line
            let attrs = self.attrs()?;
            list.push(Entry { name, attrs });
        }
        if !self.0.is_empty() {
            return Err(BadPacket);
        }
        Ok(list)
    }
}

/// One packet (without its length) as the request id and the answer.
pub fn decode(packet: &[u8]) -> Result<(u32, Answer), BadPacket> {
    let mut b = Body(packet);
    let kind = b.u8()?;
    let id = b.u32()?;
    let answer = match kind {
        101 => {
            let code = b.u32()?;
            // old servers leave out the message and its language
            let mut message = Vec::new();
            if !b.0.is_empty() {
                message = b.str()?.to_vec();
            }
            if !b.0.is_empty() {
                b.str()?;
            }
            Answer::Status { code, message }
        }
        102 => {
            let handle = b.str()?;
            if handle.len() > MAX_HANDLE {
                return Err(BadPacket);
            }
            Answer::Handle(handle.to_vec())
        }
        103 => Answer::Data(b.str()?.to_vec()),
        104 => Answer::Name(b.names()?),
        105 => Answer::Attrs(b.attrs()?),
        201 => Answer::Extended(b.0.to_vec()),
        _ => return Err(BadPacket),
    };
    Ok((id, answer))
}

/// Extensions a server announced, as (name, data).
pub type Extensions = Vec<(Vec<u8>, Vec<u8>)>;

/// The answer to INIT.
pub fn decode_version(packet: &[u8]) -> Result<(u32, Extensions), BadPacket> {
    let mut b = Body(packet);
    if b.u8()? != 2 {
        return Err(BadPacket);
    }
    let version = b.u32()?;
    let mut extensions = Vec::new();
    while !b.0.is_empty() {
        extensions.push((b.str()?.to_vec(), b.str()?.to_vec()));
    }
    Ok((version, extensions))
}

/// What `statvfs@openssh.com` tells.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatVfs {
    pub bsize: u64,
    pub frsize: u64,
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub favail: u64,
    pub fsid: u64,
    pub flag: u64,
    pub namemax: u64,
}

pub fn decode_statvfs(reply: &[u8]) -> Result<StatVfs, BadPacket> {
    let mut b = Body(reply);
    Ok(StatVfs {
        bsize: b.u64()?,
        frsize: b.u64()?,
        blocks: b.u64()?,
        bfree: b.u64()?,
        bavail: b.u64()?,
        files: b.u64()?,
        ffree: b.u64()?,
        favail: b.u64()?,
        fsid: b.u64()?,
        flag: b.u64()?,
        namemax: b.u64()?,
    })
}

/// The longest read and write of `limits@openssh.com`; 0 means not said.
pub fn decode_limits(reply: &[u8]) -> Result<(u64, u64), BadPacket> {
    let mut b = Body(reply);
    b.u64()?; // the longest packet
    let read = b.u64()?;
    let write = b.u64()?;
    b.u64()?; // open handles
    Ok((read, write))
}

/// One packet without its length. `InvalidData` when the length is none a
/// server may send; nothing is allocated for it then.
pub fn read_packet(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_PACKET {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut packet = vec![0; len];
    r.read_exact(&mut packet)?;
    Ok(packet)
}
