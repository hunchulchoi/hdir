//! The properties popup (Alt+I / Alt+Enter): what the cursor entry is.
//!
//! The popup opens at once with what the panel's list already knows, then a
//! worker thread reads the rest and the table fills in: for a local entry
//! `stat`, link target, owner and group names, the start of the file,
//! extended attributes and (for an archive file) its statistics
//! ([`collect`]); for a server entry one `stat` over ssh
//! ([`crate::props_remote`]). A folder's total size is counted beside that
//! read ([`crate::props_count`]). Turning facts into table rows ([`rows`]) is
//! pure. An entry inside an archive only shows what its list knows.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Instant, SystemTime};

use ratatui::crossterm::event::{KeyCode, KeyEvent};

use crate::compare_view::sanitize_upto;
use crate::i18n::t;
use crate::panel::{Entry, EntryKind, Panel};
use crate::props_count::{Counter, Room, Running, Shown, State};
use crate::session::RemoteSession;
use crate::vfs::Location;

/// One table row: label, value (both safe to draw).
pub type Row = (String, String);

/// Longest value kept, in columns (the view cuts it again to its width).
pub const MAX_VALUE_COLS: usize = 512;
/// Collector threads allowed to run at once.
pub const DEFAULT_MAX_WORKERS: usize = 2;
/// Bytes of a file read to tell what it is.
const SNIFF_BYTES: usize = 4096;
/// Largest tar (plain or gzip) read for the statistics of an archive file:
/// its list is only found by reading through it. A zip lists from its end.
const ARCHIVE_SCAN_LIMIT: u64 = 256 * 1024 * 1024;

/// Whether to read an archive file's list for the popup.
fn scan_archive(kind: crate::archive::Kind, size: u64) -> bool {
    use crate::archive::Kind;
    matches!(kind, Kind::Zip | Kind::SevenZ | Kind::Egg) || size <= ARCHIVE_SCAN_LIMIT
}

/// Largest file hashed automatically in the properties popup (4 MiB).
/// Larger files can still be hashed on demand via the checksum action.
const PROPS_HASH_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    File,
    Dir,
    Symlink,
    Fifo,
    Socket,
    BlockDev,
    CharDev,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkState {
    Ok,
    Broken,
    Loop,
    Unknown(String),
}

/// A user or group: its name (when one is known) and number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub name: Option<String>,
    pub id: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkInfo {
    /// The target as written in the link.
    pub target: Option<String>,
    /// The real path it leads to (`canonicalize`).
    pub resolved: Option<String>,
    pub state: Option<LinkState>,
    pub target_kind: Option<Kind>,
    pub target_size: Option<u64>,
    /// The content of the target is not on this computer.
    pub target_not_downloaded: bool,
}

/// Everything known about one entry; a missing value is not shown.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    pub name: String,
    pub path: Option<String>,
    pub kind: Kind,
    /// What the file's start looks like ("Text", "PNG image", ...).
    pub content: Option<String>,
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// Status change time (ctime), unix only.
    pub changed: Option<SystemTime>,
    /// Unix permission bits (setuid and friends included).
    pub mode: Option<u32>,
    pub owner: Option<Ident>,
    pub group: Option<Ident>,
    pub nlink: Option<u64>,
    pub inode: Option<u64>,
    /// Windows attribute bits.
    pub attrs: Option<u32>,
    pub link: Option<LinkInfo>,
    /// Lowercase hex SHA-256 digest (computed for local files up to [`PROPS_HASH_LIMIT`]).
    pub sha256: Option<String>,
    /// Lowercase hex MD5 digest (computed for local files up to [`PROPS_HASH_LIMIT`]).
    pub md5: Option<String>,
    /// Why there are none: the file changed while it was read.
    pub hash_note: Option<String>,
    /// MIME type (`file --mime-type` on a server).
    pub mime: Option<String>,
    /// Extended attributes (macOS, Linux; capped).
    pub xattrs: Vec<crate::props_xattr::Xattr>,
    /// Attributes left out past the cap.
    pub xattrs_more: usize,
    /// Its content is not on this computer: nothing of it was read.
    pub not_downloaded: bool,
    /// What an archive file holds.
    pub archive: Option<crate::props_archive::Stats>,
    /// Why an archive file's contents are not shown.
    pub archive_note: Option<String>,
}

// ------------------------------------------------------------ pure: rows

/// An untrusted string made safe to draw and cut to a sane length.
fn clean(s: &str) -> String {
    use unicode_width::UnicodeWidthChar;
    let c = sanitize_upto(s, MAX_VALUE_COLS);
    if unicode_width::UnicodeWidthStr::width(c.as_str()) <= MAX_VALUE_COLS {
        return c;
    }
    // cut: keep MAX_VALUE_COLS - 1 columns and say so
    let mut out = String::new();
    let mut cols = 0;
    for ch in c.chars() {
        let w = ch.width().unwrap_or(0);
        if cols + w > MAX_VALUE_COLS - 1 {
            break;
        }
        out.push(ch);
        cols += w;
    }
    out.push('…');
    out
}

fn kind_text(k: Kind) -> &'static str {
    match k {
        Kind::File => t("파일", "File"),
        Kind::Dir => t("폴더", "Folder"),
        Kind::Symlink => t("심볼릭 링크", "Symbolic link"),
        Kind::Fifo => t("FIFO (파이프)", "FIFO (pipe)"),
        Kind::Socket => t("소켓", "Socket"),
        Kind::BlockDev => t("블록 장치", "Block device"),
        Kind::CharDev => t("문자 장치", "Character device"),
        Kind::Other => t("기타", "Other"),
    }
}

/// The first character of `ls -l` for a kind.
fn type_char(k: Kind) -> char {
    match k {
        Kind::File | Kind::Other => '-',
        Kind::Dir => 'd',
        Kind::Symlink => 'l',
        Kind::Fifo => 'p',
        Kind::Socket => 's',
        Kind::BlockDev => 'b',
        Kind::CharDev => 'c',
    }
}

pub(crate) fn size_text(n: u64) -> String {
    if n < 1024 {
        crate::tr!("{n} 바이트", "{n} bytes")
    } else {
        crate::tr!(
            "{} ({n} 바이트)",
            "{} ({n} bytes)",
            crate::ui::human_size(n)
        )
    }
}

fn ident_text(i: &Ident) -> String {
    let name = i.name.as_deref().map(clean);
    match (name, i.id) {
        (Some(n), Some(id)) if n != id.to_string() => format!("{n} ({id})"),
        (Some(n), _) => n,
        (None, Some(id)) => id.to_string(),
        (None, None) => String::new(),
    }
}

fn attrs_text(attrs: u32) -> String {
    let words: Vec<&str> = [
        (0x1, t("읽기 전용", "read-only")),
        (0x2, t("숨김", "hidden")),
        (0x4, t("시스템", "system")),
        (0x20, t("보관", "archive")),
    ]
    .iter()
    .filter(|(m, _)| attrs & m != 0)
    .map(|(_, w)| *w)
    .collect();
    let words = if words.is_empty() {
        "-".to_string()
    } else {
        words.join(", ")
    };
    format!("{} ({words})", crate::classic::win_attrs(attrs))
}

fn state_text(s: &LinkState) -> String {
    match s {
        LinkState::Ok => t("정상", "OK").to_string(),
        LinkState::Broken => t("깨짐 (대상 없음)", "Broken").to_string(),
        LinkState::Loop => t("순환", "Circular").to_string(),
        LinkState::Unknown(why) => crate::tr!("확인 못함: {}", "Unknown: {}", clean(why)),
    }
}

/// The rows for `f`; `time` shows a moment.
pub fn rows(f: &Facts, time: &dyn Fn(SystemTime) -> String) -> Vec<Row> {
    let mut out: Vec<Row> = Vec::new();
    let mut put = |label: &str, value: String| out.push((label.to_string(), value));
    put(t("이름", "Name"), clean(&f.name));
    if let Some(p) = &f.path {
        put(t("경로", "Path"), clean(p));
    }
    let kind_or_away = |kind, away| {
        if away && kind == Kind::File {
            t("내려받지 않은 클라우드 파일", "cloud file, not downloaded")
        } else {
            kind_text(kind)
        }
    };
    let kind = kind_or_away(f.kind, f.not_downloaded);
    put(t("종류", "Type"), kind.to_string());
    if let Some(c) = &f.content {
        put(t("내용", "Content"), clean(c));
    }
    if let Some(m) = &f.mime {
        put(t("MIME 유형", "MIME type"), clean(m));
    }
    if let Some(n) = f.size {
        put(t("크기", "Size"), size_text(n));
    }
    for (label, at) in [
        (t("수정", "Modified"), f.modified),
        (t("접근", "Accessed"), f.accessed),
        (t("생성", "Created"), f.created),
        (t("변경", "Changed"), f.changed),
    ] {
        if let Some(at) = at {
            put(label, time(at));
        }
    }
    if let Some(mode) = f.mode {
        put(
            t("권한", "Permissions"),
            format!(
                "{:04o} ({}{})",
                mode & 0o7777,
                type_char(f.kind),
                crate::classic::unix_perm(mode)
            ),
        );
    }
    if let Some(a) = f.attrs {
        put(t("속성", "Attributes"), attrs_text(a));
    }
    if let Some(o) = &f.owner {
        put(t("소유자", "Owner"), ident_text(o));
    }
    if let Some(g) = &f.group {
        put(t("그룹", "Group"), ident_text(g));
    }
    if let Some(n) = f.nlink {
        put(t("링크 수", "Links"), n.to_string());
    }
    if let Some(n) = f.inode {
        put(t("아이노드", "Inode"), n.to_string());
    }
    if let Some(l) = &f.link {
        if let Some(target) = &l.target {
            put(t("링크 대상", "Link target"), clean(target));
        }
        if let Some(r) = &l.resolved {
            put(t("실제 경로", "Real path"), clean(r));
        }
        if let Some(s) = &l.state {
            put(t("링크 상태", "Link state"), state_text(s));
        }
        if let Some(k) = l.target_kind {
            let kind = kind_or_away(k, l.target_not_downloaded);
            put(t("대상 종류", "Target type"), kind.to_string());
        }
        if let Some(n) = l.target_size {
            put(t("대상 크기", "Target size"), size_text(n));
        }
    }
    if let Some(h) = &f.sha256 {
        put("SHA-256", h.clone());
    }
    if let Some(h) = &f.md5 {
        put("MD5", h.clone());
    }
    if let Some(n) = &f.hash_note {
        put(t("체크섬", "Checksum"), n.clone());
    }
    if let Some(a) = &f.archive {
        archive_rows(a, &mut put);
    }
    if let Some(n) = &f.archive_note {
        put(t("압축 파일", "Archive"), clean(n));
    }
    for x in &f.xattrs {
        let size = size_text(x.size as u64);
        let value = match &x.value {
            Some(v) => format!("{} ({size})", clean(v)),
            None => size,
        };
        put(&format!("xattr {}", clean(&x.name)), value);
    }
    if f.xattrs_more > 0 {
        put(
            t("확장 속성", "Extended attributes"),
            crate::tr!(
                "{}개 더 있음 (표시 안 함)",
                "{} more not shown",
                f.xattrs_more
            ),
        );
    }
    out
}

/// The rows of an archive's statistics.
fn archive_rows(a: &crate::props_archive::Stats, put: &mut impl FnMut(&str, String)) {
    let mut entries = crate::tr!(
        "파일 {}개, 폴더 {}개",
        "{} files, {} folders",
        a.files,
        a.folders
    );
    if a.links > 0 {
        entries.push_str(&crate::tr!(", 링크 {}개", ", {} links", a.links));
    }
    if a.truncated {
        entries.push_str(t(
            " (앞쪽 항목만 읽음)",
            " (only the first entries were read)",
        ));
    }
    put(t("항목", "Entries"), entries);
    if a.total > 0 || a.files > 0 {
        put(t("압축 전", "Unpacked"), size_text(a.total));
    }
    // a plain tar is as big as what it holds: no packed size, no ratio
    if a.compressed {
        put(t("압축 후", "Packed"), size_text(a.packed));
        if a.total > 0 && !a.truncated {
            put(
                t("압축률", "Ratio"),
                format!("{:.1}%", a.packed as f64 * 100.0 / a.total as f64),
            );
        }
    }
    if let Some((name, n)) = &a.largest {
        put(
            t("가장 큰 항목", "Largest entry"),
            format!("{} ({})", clean(name), crate::ui::human_size(*n)),
        );
    }
}

/// Where a panel's list comes from: it decides how a path is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Local,
    /// Inside an archive file: the panel's own path form (archive file path,
    /// then the folders in it), as the panel title shows it.
    Archive,
    /// A server path: always `/`, whatever this machine uses.
    Remote,
}

/// A server folder as the panel holds it, written the server's way.
/// On Windows `Path::join` put `\\` between the folders (see
/// [`crate::platform::remote_bytes`]); elsewhere a backslash is a name's own.
pub fn remote_dir(dir: &str, windows: bool) -> String {
    if windows {
        dir.replace('\\', "/")
    } else {
        dir.to_string()
    }
}

/// `dir` and `name` joined as a server writes paths.
pub fn join_remote(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

fn entry_path(dir: &Path, name: &std::ffi::OsStr, origin: Origin) -> String {
    match origin {
        Origin::Remote => join_remote(
            &remote_dir(&dir.to_string_lossy(), cfg!(windows)),
            &name.to_string_lossy(),
        ),
        Origin::Local | Origin::Archive => crate::platform::shown(&dir.join(name)),
    }
}

/// What a panel's list knows about `e` (a folder `dir` holds it).
/// `win_attrs`: the listing carries Windows attribute bits, not a unix mode
/// (a local Windows panel).
pub fn facts_from_entry(e: &Entry, dir: &Path, origin: Origin, win_attrs: bool) -> Facts {
    let kind = match e.kind {
        EntryKind::Dir => Kind::Dir,
        EntryKind::Symlink { .. } => Kind::Symlink,
        EntryKind::File | EntryKind::Parent => Kind::File,
    };
    let own_attrs = win_attrs;
    Facts {
        name: e.name.clone(),
        path: Some(entry_path(dir, &e.os_name, origin)),
        kind,
        size: (!e.extra.no_size && kind != Kind::Dir).then_some(e.size),
        modified: e.modified,
        mode: (!e.extra.no_mode && !own_attrs).then_some(e.mode),
        owner: e.extra.owner_name().map(|n| Ident {
            name: Some(n.to_string()),
            id: e.extra.uid,
        }),
        attrs: (own_attrs && e.extra.attrs != 0).then_some(e.extra.attrs),
        link: e.extra.link.as_ref().map(|t| LinkInfo {
            target: Some(t.to_string()),
            ..LinkInfo::default()
        }),
        ..Facts::default()
    }
}

// --------------------------------------------------------- IO: collecting

#[cfg(unix)]
fn kind_of(ft: std::fs::FileType) -> Kind {
    use std::os::unix::fs::FileTypeExt;
    if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else if ft.is_fifo() {
        Kind::Fifo
    } else if ft.is_socket() {
        Kind::Socket
    } else if ft.is_block_device() {
        Kind::BlockDev
    } else if ft.is_char_device() {
        Kind::CharDev
    } else {
        Kind::Other
    }
}

#[cfg(not(unix))]
fn kind_of(ft: std::fs::FileType) -> Kind {
    if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_dir() {
        Kind::Dir
    } else if ft.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

/// The path to hand to the file system (long Windows paths need a prefix).
fn fs_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        // the item itself, not what a plain spelling of `foo.` would reach
        crate::platform::long_path(&crate::platform::exact(path))
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}

fn is_loop(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::ELOOP)
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

/// A path part that should be a folder is a file.
fn is_not_dir(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        e.raw_os_error() == Some(libc::ENOTDIR)
    }
    #[cfg(not(unix))]
    {
        let _ = e;
        false
    }
}

fn link_info(p: &Path) -> LinkInfo {
    let target = std::fs::read_link(p)
        .map(|t| t.to_string_lossy().into_owned())
        .ok();
    let mut info = LinkInfo {
        target,
        ..LinkInfo::default()
    };
    match std::fs::canonicalize(p) {
        Ok(real) => {
            info.resolved = Some(strip_verbatim(&real.to_string_lossy()));
            info.state = Some(LinkState::Ok);
            if let Ok(m) = std::fs::metadata(p) {
                let k = kind_of(m.file_type());
                info.target_kind = Some(k);
                info.target_size = (k != Kind::Dir).then_some(m.len());
            }
        }
        Err(e) => info.state = Some(state_of_error(&e)),
    }
    info
}

/// How a failed `canonicalize` of a link reads.
fn state_of_error(e: &std::io::Error) -> LinkState {
    if is_loop(e) {
        LinkState::Loop
    } else if e.kind() == std::io::ErrorKind::NotFound || is_not_dir(e) {
        LinkState::Broken
    } else {
        LinkState::Unknown(e.to_string())
    }
}

/// A path as Windows `canonicalize` returns it, without the `\\?\` prefix
/// (`\\?\UNC\srv\share` is `\\srv\share`). Other paths stay as they are.
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        if b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && b.get(2).is_none_or(|c| *c == b'\\')
        {
            return rest.to_string();
        }
    }
    path.to_string()
}

/// What the start of a plain file looks like. Opens without following a link
/// and without blocking on a fifo swapped in since the `lstat`.
fn content_kind(p: &Path, size: u64) -> Option<String> {
    let file = crate::platform::open_source(p).ok().flatten()?;
    sniff(file, size)
}

/// [`content_kind`] on an opened file.
fn sniff(file: std::fs::File, size: u64) -> Option<String> {
    use std::io::Read;
    // the lstat said "plain file"; what got opened may be something else now
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut buf = Vec::new();
    file.take((SNIFF_BYTES + 3) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    let limits = crate::preview::Limits {
        max_bytes: SNIFF_BYTES,
        max_lines: 20,
    };
    Some(match crate::preview::classify_with(&buf, size, limits) {
        crate::preview::Preview::Text { .. } => t("텍스트", "Text").to_string(),
        crate::preview::Preview::Empty => t("빈 파일", "Empty file").to_string(),
        crate::preview::Preview::Binary { kind, .. } => kind.to_string(),
        _ => return None,
    })
}

/// Read everything about the local `path` (blocking: run it on a worker).
pub fn collect(path: &Path) -> Result<Facts, String> {
    collect_with(path, &mut |_| {})
}

/// [`collect`], telling `hashed` how many bytes the checksum has read.
fn collect_with(path: &Path, hashed: &mut dyn FnMut(u64)) -> Result<Facts, String> {
    collect_marked(
        path,
        &crate::cloud::listed_away,
        &crate::cloud::is_not_downloaded,
        &crate::cloud::path_not_downloaded,
        hashed,
    )
}

/// [`collect_with`], with what tells that an entry, and what a link's path
/// leads to, is not downloaded (tests give their own).
fn collect_marked(
    path: &Path,
    listed: &dyn Fn(&Path) -> Option<crate::cloud::ListedEntry>,
    away: &dyn Fn(&std::fs::Metadata) -> bool,
    leads_away: &dyn Fn(&Path) -> bool,
    hashed: &mut dyn FnMut(u64),
) -> Result<Facts, String> {
    let named = || Facts {
        name: path
            .file_name()
            .map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy())
            .into_owned(),
        path: Some(crate::platform::shown(path)),
        ..Facts::default()
    };
    // any other look at it opens it, which may download it
    if let Some(e) = listed(path) {
        return Ok(Facts {
            kind: if e.dir { Kind::Dir } else { Kind::File },
            size: (!e.dir).then_some(e.size),
            modified: e.modified,
            accessed: e.accessed,
            created: e.created,
            attrs: Some(e.attributes),
            not_downloaded: true,
            ..named()
        });
    }
    let p = fs_path(path);
    let meta = std::fs::symlink_metadata(&p).map_err(|e| e.to_string())?;
    let kind = kind_of(meta.file_type());
    let mut f = Facts {
        kind,
        size: (kind != Kind::Dir).then_some(meta.len()),
        modified: meta.modified().ok(),
        accessed: meta.accessed().ok(),
        created: meta.created().ok(),
        // reading it would start a download: asked before anything is read
        not_downloaded: away(&meta),
        ..named()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (uid, gid) = (meta.uid(), meta.gid());
        f.changed = u64::try_from(meta.ctime()).ok().map(|s| {
            std::time::UNIX_EPOCH
                + std::time::Duration::new(s, meta.ctime_nsec().clamp(0, 999_999_999) as u32)
        });
        f.mode = Some(meta.mode() & 0o7777);
        f.nlink = Some(meta.nlink());
        f.inode = Some(meta.ino());
        f.owner = Some(Ident {
            name: Some(crate::panel::owner_for(uid).to_string()),
            id: Some(uid),
        });
        f.group = Some(Ident {
            name: group_name(gid),
            id: Some(gid),
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        f.attrs = Some(meta.file_attributes());
    }
    if !f.not_downloaded && matches!(kind, Kind::File | Kind::Dir | Kind::Symlink) {
        let x = crate::props_xattr::list(&p);
        f.xattrs = x.attrs;
        f.xattrs_more = x.more;
    }
    match kind {
        Kind::Symlink => {
            let mut link = link_info(&p);
            // asked as a preview asks: no content is read
            link.target_not_downloaded = link.target_kind.is_some() && leads_away(path);
            f.link = Some(link);
        }
        Kind::File if !f.not_downloaded => {
            f.content = content_kind(&p, meta.len());
            if let Some(k) = crate::props_archive::kind_of(path)
                && scan_archive(k, meta.len())
            {
                match crate::props_archive::stats(&p, k) {
                    Ok(a) => f.archive = Some(a),
                    Err(why) => f.archive_note = Some(why),
                }
            }
            match crate::checksum::hash_small_file_with(&p, PROPS_HASH_LIMIT, hashed) {
                Ok(Some(d)) => {
                    f.sha256 = Some(d.sha256);
                    f.md5 = Some(d.md5);
                }
                Err(e) if crate::checksum::is_unsteady(&e) => f.hash_note = Some(e.to_string()),
                // too large or unreadable: the rows are left out
                _ => {}
            }
        }
        _ => {}
    }
    Ok(f)
}

/// One `getgrgid_r` call into `buf`: the name found, none (no such group),
/// or the error code.
#[cfg(unix)]
type GroupCall<'a> = &'a dyn Fn(u32, &mut [u8]) -> Result<Option<String>, i32>;

/// The lookup loop behind [`group_name`]: grows the buffer on `ERANGE`,
/// retries `EINTR`, and turns any other error into "no name".
#[cfg(unix)]
fn group_name_with(gid: u32, call: GroupCall) -> Option<String> {
    let mut buf = vec![0u8; 1024];
    for _ in 0..24 {
        match call(gid, &mut buf) {
            Ok(name) => return name,
            // a group with many members needs a big buffer
            Err(libc::ERANGE) if buf.len() < 1 << 20 => buf.resize(buf.len() * 2, 0),
            Err(libc::EINTR) => {}
            Err(_) => return None,
        }
    }
    None
}

/// The real `getgrgid_r`.
#[cfg(unix)]
fn group_call(gid: u32, buf: &mut [u8]) -> Result<Option<String>, i32> {
    use std::ffi::CStr;
    let mut grp: libc::group = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::group = std::ptr::null_mut();
    // SAFETY: `grp` and `buf` outlive the call; `getgrgid_r` only writes
    // inside them, and `gr_name` points into `buf` when `found` is set.
    let rc = unsafe {
        libc::getgrgid_r(
            gid as libc::gid_t,
            &mut grp,
            buf.as_mut_ptr().cast(),
            buf.len(),
            &mut found,
        )
    };
    if rc != 0 {
        return Err(rc);
    }
    if found.is_null() || grp.gr_name.is_null() {
        return Ok(None);
    }
    // SAFETY: non-null, NUL-terminated inside `buf`.
    let name = unsafe { CStr::from_ptr(grp.gr_name) };
    Ok(Some(name.to_string_lossy().into_owned()))
}

/// The group name of `gid`, if the system knows one.
#[cfg(unix)]
pub fn group_name(gid: u32) -> Option<String> {
    group_name_with(gid, &group_call)
}

// ------------------------------------------------------------ popup state

/// Reads one entry's details; tests inject a fake.
pub type Collector = Arc<dyn Fn(&Path) -> Result<Facts, String> + Send + Sync>;

/// Reads one server entry's details over ssh (blocking).
pub type RemoteCollector =
    Arc<dyn Fn(&RemoteSession, &Path) -> Result<Facts, String> + Send + Sync>;

/// What a worker reads.
#[derive(Debug, Clone)]
pub enum Job {
    Local(PathBuf),
    Remote(Arc<RemoteSession>, PathBuf),
}

type Msg = (u64, Result<Facts, String>);

/// The open popup.
#[derive(Debug, Clone, Default)]
pub struct Popup {
    /// Which opening this is: results of another one are dropped.
    pub serial: u64,
    /// The table (without the status rows).
    pub rows: Vec<Row>,
    /// A worker is still reading.
    pub loading: bool,
    /// Why the details are missing, if they are.
    pub note: Option<String>,
    pub scroll: usize,
    /// Table rows that fit on screen (set when drawn).
    pub height: usize,
    /// Lines the table takes at the width it was drawn at (0: not drawn yet).
    pub lines: usize,
    /// What to read once a worker slot is free.
    pub pending: Option<Job>,
    /// A folder's total size (no rows without it).
    pub count: Option<Shown>,
    /// What to count once a count slot is free.
    pub uncounted: Option<PathBuf>,
    /// The screen line after the count rows (set when drawn).
    pub counted_to: Option<usize>,
}

impl Popup {
    /// `rows` plus a folder's count and the status rows ("reading...", a
    /// note).
    pub fn display_rows(&self) -> Vec<Row> {
        self.table().into_iter().map(|(row, _)| row).collect()
    }

    /// [`Popup::display_rows`], with the room of each count row.
    pub fn table(&self) -> Vec<(Row, Option<Room>)> {
        let mut r: Vec<(Row, Option<Room>)> = self.rows.iter().map(|r| (r.clone(), None)).collect();
        if let Some(c) = &self.count {
            let kind = t("종류", "Type");
            let at = self
                .rows
                .iter()
                .position(|(l, _)| l == kind)
                .map_or(self.rows.len(), |i| i + 1);
            let counted = crate::props_count::rows(c)
                .into_iter()
                .map(|c| (c.row, Some(c.room)));
            r.splice(at..at, counted);
        }
        if self.loading {
            let status = (
                t("상태", "Status").to_string(),
                t("읽는 중…", "Reading…").to_string(),
            );
            r.push((status, None));
        }
        if let Some(n) = &self.note {
            r.push(((t("안내", "Note").to_string(), clean(n)), None));
        }
        r
    }

    fn max_scroll(&self) -> usize {
        let total = match self.lines {
            0 => self.display_rows().len(),
            n => n,
        };
        total.saturating_sub(self.height)
    }
}

/// Why no reader was started.
enum SpawnErr {
    /// The pool is full.
    Busy,
    Failed(String),
}

fn busy_note() -> String {
    t(
        "자세한 정보를 읽는 중인 이전 요청이 끝나지 않음",
        "An earlier request for details has not finished",
    )
    .to_string()
}

/// Counts a running reader; dropping it (even in a panic) frees the slot.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(live: &Arc<AtomicUsize>) -> Slot {
        live.fetch_add(1, Ordering::SeqCst);
        Slot(Arc::clone(live))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The popup's state, its worker bookkeeping and its injected parts.
pub struct Props {
    pub collector: Collector,
    pub remote_collector: RemoteCollector,
    /// Counts a local folder.
    pub counter: Counter,
    /// The form of a folder's path the counter is given (tests look where it
    /// is asked).
    pub count_path: Arc<dyn Fn(&Path) -> PathBuf + Send + Sync>,
    pub time_fmt: fn(SystemTime) -> String,
    pub max_workers: usize,
    pub open: Option<Popup>,
    serial: u64,
    live: Arc<AtomicUsize>,
    /// A cancelled count may run this long before it counts as stuck.
    pub stuck_after: std::time::Duration,
    /// The count behind the open popup.
    counting: Option<Running>,
    /// Counts that were stopped, whose threads may still run.
    lingering: Vec<(Weak<()>, Instant)>,
    /// Count threads alive (tests look). Counts are not in the readers'
    /// budget: one can take minutes or hang on a dead mount, and must not
    /// keep the next popup from reading its ordinary facts. They have the
    /// disk usage pane's rule instead: none is started while
    /// [`crate::du_view::MAX_STUCK`] stopped ones still run.
    counts: Arc<AtomicUsize>,
    /// Count threads alive, shared with the disk usage pane.
    pub count_threads: crate::du_view::CountThreads,
    tx: Sender<Msg>,
    rx: Mutex<Receiver<Msg>>,
}

impl Default for Props {
    fn default() -> Self {
        Self::new()
    }
}

impl Props {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Props {
            collector: Arc::new(collect),
            remote_collector: Arc::new(crate::props_remote::collect_remote),
            counter: crate::props_count::walk_counter(),
            count_path: Arc::new(fs_path),
            time_fmt: crate::dircmp_view::local_time,
            max_workers: DEFAULT_MAX_WORKERS,
            open: None,
            serial: 0,
            live: Arc::new(AtomicUsize::new(0)),
            stuck_after: crate::du_view::STUCK_AFTER,
            counting: None,
            lingering: Vec::new(),
            counts: Arc::new(AtomicUsize::new(0)),
            count_threads: Default::default(),
            tx,
            rx: Mutex::new(rx),
        }
    }

    /// Collector threads running now.
    pub fn live_workers(&self) -> usize {
        self.live.load(Ordering::SeqCst)
    }

    /// Folder counts running now.
    pub fn counting_workers(&self) -> usize {
        self.counts.load(Ordering::SeqCst)
    }

    /// Open the popup for the cursor entry of `panel` (nothing for `..`);
    /// true when it opened. Does no file system call: only a local panel
    /// starts a worker.
    pub fn open_entry(&mut self, panel: &Panel) -> bool {
        let Some(e) = panel.current().filter(|e| e.kind != EntryKind::Parent) else {
            return false;
        };
        // a list of found files holds local files, each read by its own path
        let local = matches!(panel.location, Location::Local | Location::List(_));
        let origin = match &panel.location {
            Location::Local | Location::List(_) => Origin::Local,
            Location::Remote(_) => Origin::Remote,
            Location::Archive(_) => Origin::Archive,
        };
        let facts = facts_from_entry(e, &panel.cwd, origin, local && cfg!(windows));
        let job = match &panel.location {
            Location::Local | Location::List(_) => Some(Job::Local(panel.path_of(&e.os_name))),
            Location::Remote(s) => Some(Job::Remote(Arc::clone(s), panel.path_of(&e.os_name))),
            Location::Archive(_) => None,
        };
        self.show_job(facts, job);
        true
    }

    /// Open the popup with `base`; `read` is the local path to read in full.
    pub fn show(&mut self, base: Facts, read: Option<PathBuf>) {
        self.show_job(base, read.map(Job::Local));
    }

    /// Open the popup with `base`; `read` is what a worker reads in full.
    pub fn show_job(&mut self, base: Facts, read: Option<Job>) {
        self.serial += 1;
        // the count of the popup this one replaces
        self.stop_count();
        let folder = base.kind == Kind::Dir;
        let mut popup = Popup {
            serial: self.serial,
            rows: rows(&base, &self.time_fmt),
            ..Popup::default()
        };
        if let Some(job) = read {
            if folder {
                self.start_count(&mut popup, &job);
            }
            match self.spawn(job.clone()) {
                Ok(()) => popup.loading = true,
                Err(SpawnErr::Busy) => {
                    popup.note = Some(busy_note());
                    // read it as soon as a slot is free
                    popup.pending = Some(job);
                }
                Err(SpawnErr::Failed(why)) => popup.note = Some(why),
            }
        }
        self.open = Some(popup);
    }

    /// Count the folder `job` reads, for `popup`.
    fn start_count(&mut self, popup: &mut Popup, job: &Job) {
        let (running, remote) = match job {
            Job::Local(path) => (self.count_local(path), false),
            // not in a count slot: closing the box kills its `ssh`, so
            // none is left behind
            Job::Remote(session, path) => (
                Ok(Ok(Running::remote(Arc::clone(session), path.clone()))),
                true,
            ),
        };
        let mut shown = Shown {
            sum: Running::nothing(remote),
            state: State::Counting,
        };
        match running {
            Ok(Ok(running)) => self.counting = Some(running),
            Ok(Err(why)) => shown.state = State::Failed(why),
            Err(waits) => {
                shown.state = waits;
                if let Job::Local(path) = job {
                    popup.uncounted = Some(path.clone());
                }
            }
        }
        popup.count = Some(shown);
    }

    /// Stop the count in progress, and remember it while its thread runs.
    fn stop_count(&mut self) {
        if let Some(Running::Local { live, .. }) = &self.counting {
            self.lingering.push((live.clone(), Instant::now()));
        }
        self.counting = None;
    }

    /// Start counting `path`, or say what it waits for: too many stopped
    /// counts are stuck, or as many counts as may run are running.
    fn count_local(&mut self, path: &Path) -> Result<Result<Running, String>, State> {
        self.lingering.retain(|(live, _)| live.strong_count() > 0);
        let stuck = self
            .lingering
            .iter()
            .filter(|(_, since)| since.elapsed() >= self.stuck_after)
            .count();
        if stuck >= crate::du_view::MAX_STUCK {
            return Err(State::Waiting);
        }
        if self.count_threads.full() {
            return Err(State::Full);
        }
        let slot = Slot::take(&self.counts);
        let started = Running::local(
            path.to_path_buf(),
            Arc::clone(&self.count_path),
            Arc::clone(&self.counter),
            slot,
        );
        if let Ok(Running::Local { live, .. }) = &started {
            self.count_threads.add(live.clone());
        }
        Ok(started)
    }

    /// Take what has been counted, and start a count that was waiting; true
    /// when the popup changed.
    fn tick_count(&mut self) -> bool {
        let waiting = self.open.as_ref().and_then(|p| p.uncounted.clone());
        if let Some(path) = waiting {
            let started = self.count_local(&path);
            let Some(p) = self.open.as_mut() else {
                return false;
            };
            let started = match started {
                Ok(started) => started,
                // still waiting, maybe for something else now
                Err(waits) => {
                    return p.count.as_mut().is_some_and(|c| {
                        let changed = c.state != waits;
                        c.state = waits;
                        changed
                    });
                }
            };
            p.uncounted = None;
            match started {
                Ok(running) => self.counting = Some(running),
                Err(why) => {
                    if let Some(c) = p.count.as_mut() {
                        c.state = State::Failed(why);
                    }
                    return true;
                }
            }
        }
        let Some(running) = self.counting.as_mut() else {
            return false;
        };
        let now = running.poll();
        if now.state != State::Counting {
            self.counting = None;
        }
        match self.open.as_mut() {
            Some(p) if p.count.as_ref() != Some(&now) => {
                p.count = Some(now);
                true
            }
            _ => false,
        }
    }

    /// Start a reader for the popup being opened, unless the pool is full.
    fn spawn(&self, job: Job) -> Result<(), SpawnErr> {
        if self.live_workers() >= self.max_workers {
            return Err(SpawnErr::Busy);
        }
        let slot = Slot::take(&self.live);
        let (collector, remote, tx, serial) = (
            Arc::clone(&self.collector),
            Arc::clone(&self.remote_collector),
            self.tx.clone(),
            self.serial,
        );
        std::thread::Builder::new()
            .name("hdir-props".into())
            .spawn(move || {
                let _slot = slot;
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &job {
                    Job::Local(path) => collector(path),
                    Job::Remote(session, path) => remote(session, path),
                }))
                .unwrap_or_else(|_| {
                    Err(t("읽는 중 오류가 남", "The read failed unexpectedly").to_string())
                });
                let _ = tx.send((serial, res));
            })
            .map(|_| ())
            .map_err(|e| {
                SpawnErr::Failed(crate::tr!(
                    "스레드를 만들 수 없음: {e}",
                    "Cannot start a thread: {e}"
                ))
            })
    }

    pub fn close(&mut self) {
        // an unfinished read of this popup must not land in the next one
        self.serial += 1;
        self.stop_count();
        self.open = None;
    }

    /// Apply finished reads and start a read that was waiting for a free
    /// worker; true when the popup changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = self.tick_count();
        let done: Vec<Msg> = match self.rx.lock() {
            Ok(rx) => rx.try_iter().collect(),
            Err(_) => return false,
        };
        // the count goes once the popup is no longer borrowed
        let mut stop = false;
        for (serial, res) in done {
            let Some(p) = self.open.as_mut().filter(|p| p.serial == serial) else {
                continue;
            };
            p.loading = false;
            match res {
                Ok(f) => {
                    // replaced since it was listed: nothing left to count
                    if f.kind != Kind::Dir {
                        p.count = None;
                        p.uncounted = None;
                        stop = true;
                    }
                    p.rows = rows(&f, &self.time_fmt);
                }
                Err(e) => {
                    p.note = Some(clean(&crate::tr!("읽지 못함: {e}", "Could not read: {e}")));
                }
            }
            changed = true;
        }
        if stop {
            self.stop_count();
        }
        let waiting = self.open.as_ref().and_then(|p| p.pending.clone());
        if let Some(job) = waiting {
            let started = self.spawn(job);
            if let Some(p) = self.open.as_mut() {
                match started {
                    Ok(()) => {
                        p.pending = None;
                        p.loading = true;
                        p.note = None;
                        changed = true;
                    }
                    Err(SpawnErr::Busy) => {}
                    Err(SpawnErr::Failed(why)) => {
                        p.pending = None;
                        p.note = Some(why);
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// A key while the popup is open; `toggle` is the key that opens it.
    /// Every key is taken: none reaches the panel.
    pub fn handle_key(&mut self, key: &KeyEvent, toggle: bool) {
        if toggle || matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
            self.close();
            return;
        }
        let Some(p) = self.open.as_mut() else {
            return;
        };
        let page = p.height.max(1);
        let max = p.max_scroll();
        p.scroll = match key.code {
            KeyCode::Up => p.scroll.saturating_sub(1),
            KeyCode::Down => p.scroll + 1,
            KeyCode::PageUp => p.scroll.saturating_sub(page),
            KeyCode::PageDown => p.scroll + page,
            KeyCode::Home => 0,
            KeyCode::End => max,
            _ => p.scroll,
        }
        .min(max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{Lang, with_lang};
    use crate::panel::Extra;
    use std::ffi::OsString;
    use std::time::{Duration, UNIX_EPOCH};

    fn en<T>(f: impl FnOnce() -> T) -> T {
        with_lang(Lang::En, f)
    }

    fn time(t: SystemTime) -> String {
        format!("T{}", crate::clock::unix_secs(t))
    }

    fn at(secs: u64) -> Option<SystemTime> {
        Some(UNIX_EPOCH + Duration::from_secs(secs))
    }

    fn get<'a>(rows: &'a [Row], label: &str) -> Option<&'a str> {
        rows.iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v.as_str())
    }

    fn file_facts() -> Facts {
        Facts {
            name: "a b.txt".into(),
            path: Some("/x/a b.txt".into()),
            kind: Kind::File,
            content: Some("Text".into()),
            size: Some(1536),
            modified: at(100),
            accessed: at(200),
            created: at(50),
            mode: Some(0o644),
            owner: Some(Ident {
                name: Some("choi".into()),
                id: Some(1000),
            }),
            group: Some(Ident {
                name: Some("staff".into()),
                id: Some(20),
            }),
            nlink: Some(2),
            inode: Some(777),
            ..Facts::default()
        }
    }

    // ---- pure rows ----

    #[test]
    fn a_plain_file_shows_every_known_value() {
        en(|| {
            let r = rows(&file_facts(), &time);
            assert_eq!(get(&r, "Name"), Some("a b.txt"));
            assert_eq!(get(&r, "Path"), Some("/x/a b.txt"));
            assert_eq!(get(&r, "Type"), Some("File"));
            assert_eq!(get(&r, "Content"), Some("Text"));
            assert_eq!(get(&r, "Size"), Some("1.5K (1536 bytes)"));
            assert_eq!(get(&r, "Modified"), Some("T100"));
            assert_eq!(get(&r, "Accessed"), Some("T200"));
            assert_eq!(get(&r, "Created"), Some("T50"));
            assert_eq!(get(&r, "Permissions"), Some("0644 (-rw-r--r--)"));
            assert_eq!(get(&r, "Owner"), Some("choi (1000)"));
            assert_eq!(get(&r, "Group"), Some("staff (20)"));
            assert_eq!(get(&r, "Links"), Some("2"));
            assert_eq!(get(&r, "Inode"), Some("777"));
            assert!(get(&r, "Link target").is_none());
        });
    }

    #[test]
    fn a_folder_has_no_size_and_a_d_in_its_symbolic_mode() {
        en(|| {
            let f = Facts {
                name: "d".into(),
                kind: Kind::Dir,
                mode: Some(0o755),
                ..Facts::default()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Type"), Some("Folder"));
            assert!(get(&r, "Size").is_none());
            assert_eq!(get(&r, "Permissions"), Some("0755 (drwxr-xr-x)"));
        });
    }

    #[test]
    fn an_empty_file_says_zero_bytes() {
        en(|| {
            let f = Facts {
                size: Some(0),
                ..file_facts()
            };
            assert_eq!(get(&rows(&f, &time), "Size"), Some("0 bytes"));
        });
    }

    #[test]
    fn setuid_and_sticky_bits_show_in_the_octal_and_the_symbols() {
        en(|| {
            let f = Facts {
                mode: Some(0o4755),
                ..file_facts()
            };
            assert_eq!(
                get(&rows(&f, &time), "Permissions"),
                Some("4755 (-rwsr-xr-x)")
            );
            let d = Facts {
                kind: Kind::Dir,
                mode: Some(0o1777),
                ..file_facts()
            };
            assert_eq!(
                get(&rows(&d, &time), "Permissions"),
                Some("1777 (drwxrwxrwt)")
            );
        });
    }

    fn link_facts(link: LinkInfo) -> Facts {
        Facts {
            name: "ln".into(),
            kind: Kind::Symlink,
            link: Some(link),
            ..Facts::default()
        }
    }

    #[test]
    fn a_working_link_shows_target_real_path_state_and_the_target() {
        en(|| {
            let r = rows(
                &link_facts(LinkInfo {
                    target: Some("../real.txt".into()),
                    resolved: Some("/x/real.txt".into()),
                    state: Some(LinkState::Ok),
                    target_kind: Some(Kind::File),
                    target_size: Some(10),
                    ..LinkInfo::default()
                }),
                &time,
            );
            assert_eq!(get(&r, "Type"), Some("Symbolic link"));
            assert_eq!(get(&r, "Link target"), Some("../real.txt"));
            assert_eq!(get(&r, "Real path"), Some("/x/real.txt"));
            assert_eq!(get(&r, "Link state"), Some("OK"));
            assert_eq!(get(&r, "Target type"), Some("File"));
            assert_eq!(get(&r, "Target size"), Some("10 bytes"));
        });
    }

    #[test]
    fn broken_and_circular_links_say_so_and_have_no_target_rows() {
        en(|| {
            for (state, want) in [
                (LinkState::Broken, "Broken"),
                (LinkState::Loop, "Circular"),
                (LinkState::Unknown("denied".into()), "Unknown: denied"),
            ] {
                let r = rows(
                    &link_facts(LinkInfo {
                        target: Some("nowhere".into()),
                        state: Some(state),
                        ..LinkInfo::default()
                    }),
                    &time,
                );
                assert_eq!(get(&r, "Link state"), Some(want));
                assert_eq!(get(&r, "Link target"), Some("nowhere"));
                assert!(get(&r, "Real path").is_none());
                assert!(get(&r, "Target type").is_none());
                assert!(get(&r, "Target size").is_none());
            }
        });
    }

    #[test]
    fn control_characters_in_names_and_link_targets_are_replaced() {
        en(|| {
            let mut f = link_facts(LinkInfo {
                target: Some("t\u{1b}[31m\nx\u{202e}y".into()),
                resolved: Some("/r\u{7}".into()),
                state: Some(LinkState::Ok),
                ..LinkInfo::default()
            });
            f.name = "bad\u{1b}[2Jname\n".into();
            f.path = Some("/d/bad\u{1b}name".into());
            let r = rows(&f, &time);
            for (l, v) in &r {
                assert!(
                    !v.chars().any(|c| c.is_control() || c == '\u{202e}'),
                    "{l}: {v:?}"
                );
            }
            assert_eq!(get(&r, "Name"), Some("bad?[2Jname?"));
            assert_eq!(get(&r, "Link target"), Some("t?[31m?x?y"));
        });
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_file_that_is_not_downloaded_says_so() {
        use crate::cloud::{Attrs, Os, path_marked};
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("클라우드 it's \"a\" file");
        std::fs::write(&real, "1234567").unwrap();
        let link = t.path().join("링크 it's");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        // the mark is on the 7 byte target; the link's own metadata has none
        for (os, bit) in [(Os::Mac, 0x4000_0000), (Os::Windows, 0x40_0000)] {
            let own = move |m: &std::fs::Metadata| if m.len() == 7 { bit } else { 0 };
            let asked = |p: &Path| {
                let attrs = Attrs {
                    own: &own,
                    listed: &|_| None,
                };
                path_marked(os, p, &attrs)
            };
            let f = collect_marked(&link, &|_| None, &|_| false, &asked, &mut |_| {}).unwrap();
            assert!(!f.not_downloaded);
            for (lang, label, want) in [
                (Lang::En, "Target type", "cloud file, not downloaded"),
                (Lang::Ko, "대상 종류", "내려받지 않은 클라우드 파일"),
            ] {
                with_lang(lang, || {
                    assert_eq!(get(&rows(&f, &time), label), Some(want), "{os:?}");
                });
            }
        }
        let here = collect_marked(&link, &|_| None, &|_| false, &|_| false, &mut |_| {}).unwrap();
        en(|| assert_eq!(get(&rows(&here, &time), "Target type"), Some("File")));
    }

    #[test]
    fn a_korean_name_and_korean_labels() {
        with_lang(Lang::Ko, || {
            let f = Facts {
                name: "한글 파일.txt".into(),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "이름"), Some("한글 파일.txt"));
            assert_eq!(get(&r, "종류"), Some("파일"));
            assert_eq!(get(&r, "크기"), Some("1.5K (1536 바이트)"));
            assert!(get(&r, "Name").is_none());
        });
    }

    #[test]
    fn a_huge_name_is_capped() {
        en(|| {
            let f = Facts {
                name: "가".repeat(100_000),
                ..Facts::default()
            };
            let r = rows(&f, &time);
            let v = get(&r, "Name").unwrap();
            assert!(
                unicode_width::UnicodeWidthStr::width(v) <= MAX_VALUE_COLS,
                "{}",
                v.len()
            );
            assert!(v.ends_with('…'), "a cut value says so");
        });
    }

    #[test]
    fn windows_attributes_replace_permissions_and_owner() {
        en(|| {
            let f = Facts {
                mode: None,
                owner: None,
                group: None,
                attrs: Some(0x1 | 0x2),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Attributes"), Some("RH-- (read-only, hidden)"));
            assert!(get(&r, "Permissions").is_none());
            assert!(get(&r, "Owner").is_none());
        });
    }

    // ---- xattr, archive, mime and ctime rows ----

    #[test]
    fn xattrs_show_one_row_each_with_value_or_size() {
        en(|| {
            let f = Facts {
                xattrs: vec![
                    crate::props_xattr::Xattr {
                        name: "user.note".into(),
                        size: 5,
                        value: Some("한글 x".into()),
                    },
                    crate::props_xattr::Xattr {
                        name: "com.apple.quarantine".into(),
                        size: 2048,
                        value: None,
                    },
                    crate::props_xattr::Xattr {
                        name: "user.\u{1b}[31mred".into(),
                        size: 0,
                        value: Some("a\nb".into()),
                    },
                ],
                xattrs_more: 4,
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "xattr user.note"), Some("한글 x (5 bytes)"));
            assert_eq!(
                get(&r, "xattr com.apple.quarantine"),
                Some("2.0K (2048 bytes)")
            );
            assert!(
                r.iter()
                    .all(|(l, v)| !l.contains('\u{1b}') && !v.contains('\n')),
                "{r:?}"
            );
            assert_eq!(get(&r, "Extended attributes"), Some("4 more not shown"));
        });
    }

    #[test]
    fn no_xattrs_no_rows() {
        en(|| {
            let r = rows(&file_facts(), &time);
            assert!(
                r.iter()
                    .all(|(l, _)| !l.starts_with("xattr") && l != "Extended attributes")
            );
        });
    }

    #[test]
    fn ctime_and_mime_have_rows() {
        en(|| {
            let f = Facts {
                changed: at(300),
                mime: Some("text/plain".into()),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Changed"), Some("T300"));
            assert_eq!(get(&r, "MIME type"), Some("text/plain"));
        });
    }

    #[test]
    fn an_archive_shows_entries_sizes_ratio_and_the_largest() {
        en(|| {
            let f = Facts {
                archive: Some(crate::props_archive::Stats {
                    files: 3,
                    folders: 1,
                    links: 2,
                    total: 10_000,
                    packed: 2_500,
                    largest: Some(("docs/큰 파일.bin".into(), 9_000)),
                    truncated: false,
                    compressed: true,
                }),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Entries"), Some("3 files, 1 folders, 2 links"));
            assert_eq!(get(&r, "Unpacked"), Some("9.8K (10000 bytes)"));
            assert_eq!(get(&r, "Packed"), Some("2.4K (2500 bytes)"));
            assert_eq!(get(&r, "Ratio"), Some("25.0%"));
            assert_eq!(get(&r, "Largest entry"), Some("docs/큰 파일.bin (8.8K)"));
        });
    }

    #[test]
    fn a_plain_tar_has_no_packed_size_and_no_ratio() {
        en(|| {
            let f = Facts {
                archive: Some(crate::props_archive::Stats {
                    files: 1,
                    total: 1,
                    packed: 10_240,
                    compressed: false,
                    largest: Some(("a/b.txt".into(), 1)),
                    ..Default::default()
                }),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Unpacked"), Some("1 bytes"));
            assert_eq!(get(&r, "Packed"), None);
            assert_eq!(get(&r, "Ratio"), None);
            assert_eq!(get(&r, "Largest entry"), Some("a/b.txt (1B)"));
        });
    }

    #[test]
    fn an_archive_that_could_not_be_read_shows_why() {
        en(|| {
            let f = Facts {
                archive_note: Some("The central directory is too big\n".into()),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(
                get(&r, "Archive"),
                Some("The central directory is too big?")
            );
        });
    }

    #[test]
    fn an_empty_or_cut_archive_says_so_and_has_no_ratio() {
        en(|| {
            let f = Facts {
                archive: Some(crate::props_archive::Stats {
                    files: 5,
                    truncated: true,
                    packed: 22,
                    ..Default::default()
                }),
                ..file_facts()
            };
            let r = rows(&f, &time);
            assert_eq!(
                get(&r, "Entries"),
                Some("5 files, 0 folders (only the first entries were read)")
            );
            assert_eq!(get(&r, "Ratio"), None);
            assert_eq!(get(&r, "Largest entry"), None);
        });
    }

    #[test]
    fn the_new_rows_are_in_korean_too() {
        with_lang(Lang::Ko, || {
            let f = Facts {
                changed: at(1),
                mime: Some("a/b".into()),
                archive: Some(crate::props_archive::Stats {
                    files: 1,
                    total: 4,
                    packed: 2,
                    compressed: true,
                    ..Default::default()
                }),
                ..file_facts()
            };
            let r = rows(&f, &time);
            for l in ["변경", "MIME 유형", "항목", "압축 전", "압축 후", "압축률"] {
                assert!(get(&r, l).is_some(), "{l}: {r:?}");
            }
        });
    }

    // ---- from the list (remote, archive) ----

    fn entry(name: &str, kind: EntryKind) -> Entry {
        Entry {
            name: name.into(),
            os_name: OsString::from(name),
            kind,
            size: 42,
            modified: at(100),
            mode: 0o640,
            hidden: false,
            extra: Extra::default(),
        }
    }

    #[test]
    fn a_remote_entry_shows_what_the_list_knows() {
        en(|| {
            let mut e = entry("r.txt", EntryKind::File);
            e.extra.owner = Some("deploy".into());
            let f = facts_from_entry(&e, Path::new("/srv/app"), Origin::Remote, false);
            let r = rows(&f, &time);
            assert_eq!(get(&r, "Name"), Some("r.txt"));
            assert_eq!(get(&r, "Path"), Some("/srv/app/r.txt"));
            assert_eq!(get(&r, "Size"), Some("42 bytes"));
            assert_eq!(get(&r, "Modified"), Some("T100"));
            assert_eq!(get(&r, "Permissions"), Some("0640 (-rw-r-----)"));
            assert_eq!(get(&r, "Owner"), Some("deploy"));
            assert!(get(&r, "Accessed").is_none());
            assert!(get(&r, "Inode").is_none());
            assert!(get(&r, "Content").is_none());
        });
    }

    #[test]
    fn a_remote_link_shows_its_target_only() {
        en(|| {
            let mut e = entry(
                "ln",
                EntryKind::Symlink {
                    target_is_dir: false,
                },
            );
            e.extra.link = Some("../t".into());
            let r = rows(
                &facts_from_entry(&e, Path::new("/srv"), Origin::Remote, false),
                &time,
            );
            assert_eq!(get(&r, "Type"), Some("Symbolic link"));
            assert_eq!(get(&r, "Link target"), Some("../t"));
            assert!(get(&r, "Real path").is_none());
            assert!(get(&r, "Link state").is_none());
        });
    }

    #[test]
    fn an_archive_entry_without_mode_or_size_has_no_such_rows() {
        en(|| {
            let mut e = entry("in.zip", EntryKind::File);
            e.extra.no_mode = true;
            e.extra.no_size = true;
            let r = rows(
                &facts_from_entry(&e, Path::new("/a.zip"), Origin::Archive, false),
                &time,
            );
            assert!(get(&r, "Permissions").is_none());
            assert!(get(&r, "Size").is_none());
            assert_eq!(get(&r, "Modified"), Some("T100"));
        });
    }

    #[test]
    fn a_listed_folder_has_no_size_row() {
        en(|| {
            let e = entry("sub", EntryKind::Dir);
            let r = rows(
                &facts_from_entry(&e, Path::new("/srv"), Origin::Remote, false),
                &time,
            );
            assert_eq!(get(&r, "Type"), Some("Folder"));
            assert!(get(&r, "Size").is_none());
        });
    }

    #[test]
    fn a_local_listing_with_windows_attributes_shows_them_not_a_made_up_mode() {
        en(|| {
            let mut e = entry("w.txt", EntryKind::File);
            e.extra.attrs = 0x4;
            let f = facts_from_entry(&e, Path::new("C:\\d"), Origin::Local, true);
            assert_eq!(f.attrs, Some(0x4));
            assert_eq!(f.mode, None);
        });
    }

    // ---- collect ----

    #[test]
    fn collect_reads_a_text_file() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("한글 it's.txt");
        std::fs::write(&p, "hello\n").unwrap();
        let f = collect(&p).unwrap();
        assert_eq!(f.kind, Kind::File);
        assert_eq!(f.size, Some(6));
        assert_eq!(f.name, "한글 it's.txt");
        assert_eq!(f.path.as_deref(), Some(p.to_string_lossy().as_ref()));
        assert!(f.modified.is_some());
        en(|| {
            let f = collect(&p).unwrap();
            assert_eq!(f.content.as_deref(), Some("Text"));
        });
    }

    #[test]
    fn collect_hashes_files_up_to_the_limit_only() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("f");
        for (len, hashed) in [(PROPS_HASH_LIMIT, true), (PROPS_HASH_LIMIT + 1, false)] {
            std::fs::File::create(&p).unwrap().set_len(len).unwrap();
            let f = collect(&p).unwrap();
            assert_eq!(f.sha256.is_some(), hashed, "{len}");
            assert_eq!(f.md5.is_some(), hashed, "{len}");
        }
    }

    #[test]
    fn a_file_that_changes_while_hashed_shows_why_instead_of_a_digest() {
        use std::io::Write;
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("growing.log");
        std::fs::write(&p, b"abc").unwrap();
        en(|| {
            let mut done = false;
            let f = collect_with(&p, &mut |_| {
                if !std::mem::replace(&mut done, true) {
                    let mut o = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
                    o.write_all(b"more").unwrap();
                }
            })
            .unwrap();
            assert_eq!((&f.sha256, &f.md5), (&None, &None));
            let rows = rows(&f, &|_| String::new());
            assert!(
                rows.iter()
                    .any(|r| format!("{r:?}").contains("changed while it was read")),
                "{rows:?}"
            );
        });
    }

    #[test]
    fn collect_names_a_png_by_its_header() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("i.png");
        std::fs::write(&p, b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").unwrap();
        en(|| {
            assert_eq!(collect(&p).unwrap().content.as_deref(), Some("PNG image"));
        });
    }

    #[test]
    fn collect_an_archive_file_adds_its_statistics() {
        use std::io::Write;
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a 한글.zip");
        let mut w = zip::ZipWriter::new(std::fs::File::create(&p).unwrap());
        let o = zip::write::SimpleFileOptions::default();
        w.start_file("one.txt", o).unwrap();
        w.write_all(b"twelve bytes").unwrap();
        w.finish().unwrap();
        let a = collect(&p).unwrap().archive.expect("statistics");
        assert_eq!((a.files, a.total), (1, 12));
        assert_eq!(a.largest, Some(("one.txt".to_string(), 12)));
        // a text file and a broken archive have none
        let txt = t.path().join("a.txt");
        std::fs::write(&txt, "x").unwrap();
        assert_eq!(collect(&txt).unwrap().archive, None);
        let bad = t.path().join("bad.zip");
        std::fs::write(&bad, "not a zip").unwrap();
        let f = collect(&bad).unwrap();
        assert_eq!(f.archive, None, "no stats");
        assert!(f.archive_note.is_some(), "but it says why");
        assert_eq!(collect(&txt).unwrap().archive_note, None);
    }

    #[test]
    fn a_big_tar_is_not_scanned_but_a_big_zip_is() {
        use crate::archive::Kind as K;
        // listed from their headers, whatever their size
        for kind in [K::Zip, K::SevenZ, K::Egg] {
            assert!(scan_archive(kind, ARCHIVE_SCAN_LIMIT * 100));
        }
        assert!(scan_archive(K::TarGz, ARCHIVE_SCAN_LIMIT));
        assert!(scan_archive(K::Tar, 0));
        assert!(!scan_archive(K::TarGz, ARCHIVE_SCAN_LIMIT + 1));
        assert!(!scan_archive(K::Tar, ARCHIVE_SCAN_LIMIT + 1));
    }

    #[cfg(unix)]
    #[test]
    fn collect_reads_the_change_time_and_xattrs() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("x 'a'.txt");
        std::fs::write(&p, "x").unwrap();
        let f = collect(&p).unwrap();
        assert!(f.changed.is_some());
        let (cp, name) = (
            CString::new(p.as_os_str().as_bytes()).unwrap(),
            CString::new("user.test").unwrap(),
        );
        // SAFETY: valid C strings and a 5-byte value.
        #[cfg(target_os = "macos")]
        let rc = unsafe {
            libc::setxattr(
                cp.as_ptr(),
                name.as_ptr(),
                b"hello".as_ptr().cast(),
                5,
                0,
                0,
            )
        };
        #[cfg(not(target_os = "macos"))]
        let rc =
            unsafe { libc::setxattr(cp.as_ptr(), name.as_ptr(), b"hello".as_ptr().cast(), 5, 0) };
        if rc != 0 {
            if cfg!(target_os = "linux") {
                panic!("user xattrs must work on a Linux test file system");
            }
            eprintln!("skipped: no xattr support here");
            return;
        }
        let f = collect(&p).unwrap();
        let x = f.xattrs.iter().find(|x| x.name == "user.test").unwrap();
        assert_eq!(x.value.as_deref(), Some("hello"));
    }

    #[test]
    fn a_file_that_is_not_downloaded_is_not_read() {
        let t = tempfile::tempdir().unwrap();
        // an archive by its name, with something in it to hash and sniff
        let p = t.path().join("한 글 it's.zip");
        std::fs::write(&p, "not really a zip").unwrap();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use std::os::unix::ffi::OsStrExt;
            let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
            // SAFETY: both strings are NUL-terminated and the value is 1 byte.
            let rc = unsafe {
                #[cfg(target_os = "macos")]
                let rc = libc::setxattr(
                    c.as_ptr(),
                    c"user.test".as_ptr(),
                    b"x".as_ptr().cast(),
                    1,
                    0,
                    0,
                );
                #[cfg(target_os = "linux")]
                let rc = libc::setxattr(
                    c.as_ptr(),
                    c"user.test".as_ptr(),
                    b"x".as_ptr().cast(),
                    1,
                    0,
                );
                rc
            };
            assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
        }
        let mut read = 0;
        let f = collect_marked(&p, &|_| None, &|_| true, &|_| false, &mut |n| read += n).unwrap();
        assert_eq!(read, 0, "hashed");
        assert_eq!((f.content.as_ref(), f.sha256.as_ref()), (None, None));
        assert!(f.archive.is_none() && f.archive_note.is_none(), "{f:?}");
        assert!(f.xattrs.is_empty(), "{:?}", f.xattrs);
        assert_eq!(f.size, Some(16), "what the listing tells stays");
        for (lang, label, want) in [
            (Lang::Ko, "종류", "내려받지 않은 클라우드 파일"),
            (Lang::En, "Type", "cloud file, not downloaded"),
        ] {
            with_lang(lang, || {
                assert_eq!(get(&rows(&f, &time), label), Some(want))
            });
        }
        // a downloaded one is read as before
        let f = collect_marked(&p, &|_| None, &|_| false, &|_| false, &mut |_| {}).unwrap();
        assert!(f.sha256.is_some() && f.content.is_some(), "{f:?}");
    }

    /// An entry that must not even be opened: what the listing told is all.
    #[test]
    fn what_the_listing_says_is_not_downloaded_is_not_opened() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(9_000_000);
        // there is no such file: any look at it would fail
        let p = Path::new("no-such-folder").join("한 글 it's.zip");
        for dir in [false, true] {
            let entry = crate::cloud::ListedEntry {
                dir,
                size: 7,
                attributes: 0x4_0000,
                modified: Some(at),
                ..Default::default()
            };
            let never = |_: &std::fs::Metadata| -> bool { panic!("opened") };
            let f = collect_marked(&p, &|_| Some(entry), &never, &|_| false, &mut |_| {});
            let f = f.unwrap();
            assert!(f.not_downloaded);
            assert_eq!(f.name, "한 글 it's.zip");
            assert_eq!(f.kind, if dir { Kind::Dir } else { Kind::File });
            assert_eq!(f.size, (!dir).then_some(7));
            assert_eq!((f.modified, f.attrs), (Some(at), Some(0x4_0000)));
        }
    }

    #[test]
    fn collect_a_folder_has_no_size_and_no_content() {
        let d = tempfile::tempdir().unwrap();
        let f = collect(d.path()).unwrap();
        assert_eq!(f.kind, Kind::Dir);
        assert_eq!(f.size, None);
        assert_eq!(f.content, None);
    }

    #[test]
    fn collect_a_missing_path_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        assert!(collect(&d.path().join("gone")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn collect_unix_fields_match_the_file() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("m");
        std::fs::write(&p, "x").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        let meta = std::fs::symlink_metadata(&p).unwrap();
        let f = collect(&p).unwrap();
        assert_eq!(f.mode, Some(0o640));
        assert_eq!(f.nlink, Some(meta.nlink()));
        assert_eq!(f.inode, Some(meta.ino()));
        assert_eq!(f.owner.as_ref().and_then(|o| o.id), Some(meta.uid()));
        assert_eq!(f.group.as_ref().and_then(|o| o.id), Some(meta.gid()));
        let want_owner = crate::panel::owner_for(meta.uid()).to_string();
        assert_eq!(f.owner.unwrap().name, Some(want_owner));
        assert_eq!(f.group.unwrap().name, group_name(meta.gid()));
    }

    #[cfg(unix)]
    #[test]
    fn group_name_finds_the_own_group_or_nothing_for_a_bogus_id() {
        let gid = unsafe { libc::getgid() };
        // a sandbox may have no /etc/group entry: only check it does not panic
        let _ = group_name(gid);
        assert_eq!(group_name(u32::MAX - 7), None);
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_working_link() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("real.txt");
        std::fs::write(&real, "twelve bytes").unwrap();
        let ln = d.path().join("ln");
        std::os::unix::fs::symlink("real.txt", &ln).unwrap();
        let f = collect(&ln).unwrap();
        assert_eq!(f.kind, Kind::Symlink);
        let l = f.link.unwrap();
        assert_eq!(l.target.as_deref(), Some("real.txt"));
        assert_eq!(l.state, Some(LinkState::Ok));
        assert!(l.resolved.unwrap().ends_with("real.txt"));
        assert_eq!(l.target_kind, Some(Kind::File));
        assert_eq!(l.target_size, Some(12));
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_broken_link() {
        let d = tempfile::tempdir().unwrap();
        let ln = d.path().join("ln");
        std::os::unix::fs::symlink("nowhere", &ln).unwrap();
        let l = collect(&ln).unwrap().link.unwrap();
        assert_eq!(l.target.as_deref(), Some("nowhere"));
        assert_eq!(l.state, Some(LinkState::Broken));
        assert_eq!(l.resolved, None);
        assert_eq!(l.target_kind, None);
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_circular_link() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        std::os::unix::fs::symlink("b", &a).unwrap();
        std::os::unix::fs::symlink("a", &b).unwrap();
        let l = collect(&a).unwrap().link.unwrap();
        assert_eq!(l.state, Some(LinkState::Loop));
    }

    /// Run `f` on a thread and fail instead of hanging when it blocks.
    #[cfg(unix)]
    fn in_time<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(30))
            .expect("blocked (a fifo was opened?)")
    }

    #[cfg(unix)]
    fn mkfifo(p: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }

    #[cfg(unix)]
    #[test]
    fn collect_a_fifo_does_not_block_and_a_link_to_it_neither() {
        let d = tempfile::tempdir().unwrap();
        let fifo = d.path().join("pipe");
        mkfifo(&fifo);
        let ln = d.path().join("ln");
        std::os::unix::fs::symlink("pipe", &ln).unwrap();
        let (f1, l1) = (fifo.clone(), ln.clone());
        let a = in_time(move || collect(&f1).unwrap());
        assert_eq!(a.kind, Kind::Fifo);
        assert_eq!(a.content, None);
        let b = in_time(move || collect(&l1).unwrap());
        assert_eq!(b.kind, Kind::Symlink);
        let l = b.link.unwrap();
        assert_eq!(l.target_kind, Some(Kind::Fifo));
    }

    // ---- the popup state and its worker bound ----

    /// A collector that waits for `release` and counts its calls.
    fn gated(release: &Arc<std::sync::atomic::AtomicBool>, calls: &Arc<AtomicUsize>) -> Collector {
        let (release, calls) = (Arc::clone(release), Arc::clone(calls));
        Arc::new(move |p: &Path| {
            calls.fetch_add(1, Ordering::SeqCst);
            let start = std::time::Instant::now();
            while !release.load(Ordering::SeqCst) && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(Facts {
                name: p.file_name().unwrap().to_string_lossy().into_owned(),
                size: Some(7),
                ..Facts::default()
            })
        })
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while !ok() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn base(name: &str) -> Facts {
        Facts {
            name: name.into(),
            ..Facts::default()
        }
    }

    #[test]
    fn show_draws_the_base_rows_with_a_reading_row_then_the_full_table() {
        en(|| {
            let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let mut p = Props::new();
            p.time_fmt = time_of;
            p.collector = gated(&release, &calls);
            p.show(base("one"), Some(PathBuf::from("/x/one")));
            let open = p.open.as_ref().unwrap();
            assert!(open.loading);
            let shown = open.display_rows();
            assert_eq!(get(&shown, "Name"), Some("one"));
            assert!(shown.iter().any(|(_, v)| v == "Reading…"), "{shown:?}");
            assert!(get(&shown, "Size").is_none());
            release.store(true, Ordering::SeqCst);
            wait_until("result", || p.tick());
            let open = p.open.as_ref().unwrap();
            assert!(!open.loading);
            assert_eq!(get(&open.display_rows(), "Size"), Some("7 bytes"));
            assert!(!open.display_rows().iter().any(|(_, v)| v == "Reading…"));
        });
    }

    fn time_of(t: SystemTime) -> String {
        time(t)
    }

    /// A collector with one gate per file name: it returns once its name
    /// was released, and counts its calls.
    #[derive(Clone, Default)]
    struct PathGate {
        released: Arc<Mutex<Vec<String>>>,
        calls: Arc<AtomicUsize>,
    }

    impl PathGate {
        fn release(&self, name: &str) {
            self.released.lock().unwrap().push(name.to_string());
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn collector(&self) -> Collector {
            let (released, calls) = (Arc::clone(&self.released), Arc::clone(&self.calls));
            Arc::new(move |p: &Path| {
                calls.fetch_add(1, Ordering::SeqCst);
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                let start = std::time::Instant::now();
                while !released.lock().unwrap().contains(&name)
                    && start.elapsed() < Duration::from_secs(60)
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(Facts {
                    name,
                    size: Some(7),
                    ..Facts::default()
                })
            })
        }
    }

    #[test]
    fn a_result_after_close_or_for_an_older_popup_is_dropped() {
        en(|| {
            let gate = PathGate::default();
            let mut p = Props::new();
            p.collector = gate.collector();
            p.show(base("old"), Some(PathBuf::from("/x/old")));
            p.close();
            assert!(p.open.is_none());
            p.show(base("new"), Some(PathBuf::from("/x/new")));
            wait_until("both started", || gate.calls() == 2);
            // only the old read finishes: its result must not touch the new popup
            gate.release("old");
            wait_until("old worker done", || p.live_workers() == 1);
            assert!(!p.tick(), "nothing for the new popup yet");
            let open = p.open.as_ref().unwrap();
            assert!(open.loading, "still reading");
            assert_eq!(get(&open.rows, "Name"), Some("new"));
            assert_eq!(get(&open.rows, "Size"), None, "the old result's size");
            // now the new one finishes
            gate.release("new");
            wait_until("new result", || p.tick());
            let open = p.open.as_ref().unwrap();
            assert!(!open.loading);
            assert_eq!(get(&open.rows, "Size"), Some("7 bytes"));
        });
    }

    #[test]
    fn a_popup_that_found_the_pool_full_reads_when_a_slot_frees() {
        en(|| {
            let gate = PathGate::default();
            let mut p = Props::new();
            p.collector = gate.collector();
            p.show(base("a"), Some(PathBuf::from("/x/a")));
            p.show(base("b"), Some(PathBuf::from("/x/b")));
            wait_until("two started", || gate.calls() == 2);
            p.show(base("c"), Some(PathBuf::from("/x/c")));
            assert!(!p.open.as_ref().unwrap().loading);
            assert!(p.open.as_ref().unwrap().note.is_some());
            assert!(!p.tick(), "no slot yet: nothing starts");
            assert_eq!(gate.calls(), 2);
            gate.release("a");
            wait_until("a freed its slot", || p.live_workers() == 1);
            assert!(p.tick(), "the pending read starts");
            wait_until("c started", || gate.calls() == 3);
            let open = p.open.as_ref().unwrap();
            assert!(open.loading, "reading now");
            assert_eq!(open.note, None, "the busy note is gone");
            gate.release("c");
            wait_until("c result", || {
                p.tick();
                !p.open.as_ref().unwrap().loading
            });
            assert_eq!(get(&p.open.as_ref().unwrap().rows, "Size"), Some("7 bytes"));
            gate.release("b");
        });
    }

    #[test]
    fn a_closed_popup_does_not_start_its_pending_read() {
        en(|| {
            let gate = PathGate::default();
            let mut p = Props::new();
            p.collector = gate.collector();
            for n in ["a", "b", "c"] {
                p.show(base(n), Some(PathBuf::from(format!("/x/{n}"))));
            }
            wait_until("two started", || gate.calls() == 2);
            p.close();
            gate.release("a");
            gate.release("b");
            wait_until("pool drained", || p.live_workers() == 0);
            p.tick();
            assert_eq!(gate.calls(), 2, "nothing started for the closed popup");
        });
    }

    #[test]
    fn a_stuck_reader_is_counted_and_a_full_pool_starts_no_new_thread() {
        en(|| {
            let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let mut p = Props::new();
            p.collector = gated(&release, &calls);
            for n in ["a", "b"] {
                p.show(base(n), Some(PathBuf::from(format!("/x/{n}"))));
            }
            wait_until("two started", || calls.load(Ordering::SeqCst) == 2);
            assert_eq!(p.live_workers(), 2);
            // opening and closing again does not pile up threads
            for _ in 0..5 {
                p.show(base("c"), Some(PathBuf::from("/x/c")));
                p.close();
            }
            assert_eq!(p.live_workers(), 2);
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            p.show(base("c"), Some(PathBuf::from("/x/c")));
            let open = p.open.as_ref().unwrap();
            assert!(!open.loading, "no reading row without a reader");
            assert!(open.note.as_deref().unwrap().contains("earlier request"));
            assert_eq!(get(&open.display_rows(), "Name"), Some("c"));
            release.store(true, Ordering::SeqCst);
            wait_until("pool drained", || p.live_workers() == 0);
            // room again
            p.show(base("d"), Some(PathBuf::from("/x/d")));
            assert!(p.open.as_ref().unwrap().loading);
            wait_until("d", || p.tick() || !p.open.as_ref().unwrap().loading);
        });
    }

    #[test]
    fn a_failed_read_keeps_the_base_rows_and_says_why() {
        en(|| {
            let mut p = Props::new();
            p.collector = Arc::new(|_| Err("denied\u{1b}".into()));
            p.show(base("one"), Some(PathBuf::from("/x/one")));
            wait_until("error", || p.tick());
            let open = p.open.as_ref().unwrap();
            assert!(!open.loading);
            assert_eq!(get(&open.rows, "Name"), Some("one"));
            let note = open.note.as_deref().unwrap();
            assert!(note.contains("denied?"), "{note}");
        });
    }

    #[test]
    fn a_panicking_collector_ends_the_reading_state() {
        en(|| {
            let mut p = Props::new();
            p.collector = Arc::new(|_| panic!("boom"));
            p.show(base("one"), Some(PathBuf::from("/x/one")));
            wait_until("panic result", || p.tick());
            assert!(!p.open.as_ref().unwrap().loading);
            wait_until("worker gone", || p.live_workers() == 0);
        });
    }

    #[test]
    fn without_a_path_to_read_nothing_is_started() {
        en(|| {
            let calls = Arc::new(AtomicUsize::new(0));
            let c = Arc::clone(&calls);
            let mut p = Props::new();
            p.collector = Arc::new(move |_| {
                c.fetch_add(1, Ordering::SeqCst);
                Ok(Facts::default())
            });
            p.show(base("remote"), None);
            assert!(!p.open.as_ref().unwrap().loading);
            assert_eq!(p.live_workers(), 0);
            assert_eq!(calls.load(Ordering::SeqCst), 0);
        });
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, ratatui::crossterm::event::KeyModifiers::NONE)
    }

    fn many_rows(p: &mut Props) {
        p.show(base("x"), None);
        let o = p.open.as_mut().unwrap();
        o.rows = (0..30)
            .map(|i| (format!("L{i}"), format!("V{i}")))
            .collect();
        o.height = 10;
    }

    #[test]
    fn keys_scroll_close_and_are_swallowed() {
        let mut p = Props::new();
        many_rows(&mut p);
        let scroll = |p: &Props| p.open.as_ref().unwrap().scroll;
        p.handle_key(&key(KeyCode::Down), false);
        p.handle_key(&key(KeyCode::Down), false);
        assert_eq!(scroll(&p), 2);
        p.handle_key(&key(KeyCode::Up), false);
        assert_eq!(scroll(&p), 1);
        p.handle_key(&key(KeyCode::PageDown), false);
        assert_eq!(scroll(&p), 1 + 10);
        p.handle_key(&key(KeyCode::End), false);
        assert_eq!(scroll(&p), 20, "30 rows, 10 visible");
        p.handle_key(&key(KeyCode::Down), false);
        assert_eq!(scroll(&p), 20, "stays at the end");
        p.handle_key(&key(KeyCode::PageUp), false);
        assert_eq!(scroll(&p), 10);
        p.handle_key(&key(KeyCode::Home), false);
        assert_eq!(scroll(&p), 0);
        p.handle_key(&key(KeyCode::Char('x')), false);
        p.handle_key(&key(KeyCode::F(5)), false);
        assert!(p.open.is_some(), "other keys do nothing");
        for (code, toggle) in [
            (KeyCode::Esc, false),
            (KeyCode::Enter, false),
            (KeyCode::Char('i'), true),
        ] {
            many_rows(&mut p);
            p.handle_key(&key(code), toggle);
            assert!(p.open.is_none(), "{code:?}");
        }
    }

    // ---- review fixes ----

    /// A Windows panel builds a server folder with `Path::join`, which
    /// writes `\\`: `/srv` then `app` is `/srv\\app` there.
    #[test]
    fn a_remote_folder_joined_on_windows_is_shown_with_slashes() {
        assert_eq!(remote_dir("/srv\\app\\x", true), "/srv/app/x");
        // elsewhere a backslash is part of a name
        assert_eq!(remote_dir("/srv/a\\b", false), "/srv/a\\b");
        assert_eq!(remote_dir("/srv/app", true), "/srv/app");
    }

    #[test]
    fn join_remote_uses_slashes_and_does_not_double_them() {
        assert_eq!(join_remote("/srv/app", "r.txt"), "/srv/app/r.txt");
        assert_eq!(join_remote("/srv/app/", "r.txt"), "/srv/app/r.txt");
        assert_eq!(join_remote("/", "x"), "/x");
        assert_eq!(join_remote("C:/Users", "a b"), "C:/Users/a b");
        assert_eq!(join_remote("/s", "한글'q\\"), "/s/한글'q\\");
    }

    #[test]
    fn a_remote_path_ignores_this_hosts_separator_and_an_archive_path_follows_the_panel() {
        let e = entry("r.txt", EntryKind::File);
        let f = facts_from_entry(&e, Path::new("/srv/app"), Origin::Remote, false);
        assert_eq!(f.path.as_deref(), Some("/srv/app/r.txt"));
        let dir = Path::new("/x/a.zip").join("docs");
        let f = facts_from_entry(&e, &dir, Origin::Archive, false);
        assert_eq!(
            f.path,
            Some(dir.join("r.txt").to_string_lossy().into_owned())
        );
    }

    #[test]
    fn a_link_whose_target_cannot_be_read_has_no_link_target_row() {
        en(|| {
            let r = rows(
                &link_facts(LinkInfo {
                    target: None,
                    state: Some(LinkState::Unknown("denied".into())),
                    ..LinkInfo::default()
                }),
                &time,
            );
            assert_eq!(get(&r, "Link target"), None);
            assert_eq!(get(&r, "Link state"), Some("Unknown: denied"));
        });
    }

    #[test]
    fn strip_verbatim_removes_the_windows_prefix() {
        assert_eq!(strip_verbatim(r"\\?\C:\Users\x y"), r"C:\Users\x y");
        assert_eq!(strip_verbatim(r"\\?\UNC\srv\share\f"), r"\\srv\share\f");
        assert_eq!(strip_verbatim("/usr/lib"), "/usr/lib");
        assert_eq!(strip_verbatim(r"C:\a"), r"C:\a");
        assert_eq!(strip_verbatim(r"\\srv\share"), r"\\srv\share");
        assert_eq!(
            strip_verbatim(r"\\?\Volume{1234}\x"),
            r"\\?\Volume{1234}\x",
            "a form with no drive or share stays"
        );
    }

    #[test]
    fn the_error_of_a_failed_canonicalize_reads_as_a_link_state() {
        let io = std::io::Error::from_raw_os_error;
        assert_eq!(
            state_of_error(&std::io::Error::from(std::io::ErrorKind::NotFound)),
            LinkState::Broken
        );
        assert!(matches!(
            state_of_error(&std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            LinkState::Unknown(_)
        ));
        #[cfg(unix)]
        {
            assert_eq!(state_of_error(&io(libc::ELOOP)), LinkState::Loop);
            assert_eq!(state_of_error(&io(libc::ENOTDIR)), LinkState::Broken);
            assert_eq!(state_of_error(&io(libc::ENOENT)), LinkState::Broken);
            assert!(matches!(
                state_of_error(&io(libc::EACCES)),
                LinkState::Unknown(_)
            ));
        }
        let _ = io;
    }

    #[cfg(unix)]
    #[test]
    fn a_link_through_a_plain_file_is_broken() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("file.txt"), "x").unwrap();
        let ln = d.path().join("ln");
        std::os::unix::fs::symlink("file.txt/inner", &ln).unwrap();
        let l = collect(&ln).unwrap().link.unwrap();
        assert_eq!(l.target.as_deref(), Some("file.txt/inner"));
        assert_eq!(l.state, Some(LinkState::Broken));
    }

    #[cfg(unix)]
    fn group_calls(results: Vec<Result<Option<String>, i32>>) -> (Option<String>, Vec<usize>) {
        let seen = std::cell::RefCell::new(Vec::new());
        let queue = std::cell::RefCell::new(results.into_iter());
        let got = group_name_with(7, &|gid, buf| {
            assert_eq!(gid, 7);
            seen.borrow_mut().push(buf.len());
            queue.borrow_mut().next().unwrap_or(Err(libc::EIO))
        });
        (got, seen.into_inner())
    }

    #[cfg(unix)]
    #[test]
    fn group_lookup_grows_the_buffer_on_erange_then_returns_the_name() {
        let (got, sizes) = group_calls(vec![
            Err(libc::ERANGE),
            Err(libc::ERANGE),
            Ok(Some("staff".into())),
        ]);
        assert_eq!(got.as_deref(), Some("staff"));
        assert_eq!(sizes, [1024, 2048, 4096]);
    }

    #[cfg(unix)]
    #[test]
    fn group_lookup_stops_growing_at_a_megabyte() {
        let calls = std::cell::Cell::new(0);
        let biggest = std::cell::Cell::new(0);
        let got = group_name_with(1, &|_, buf| {
            calls.set(calls.get() + 1);
            biggest.set(biggest.get().max(buf.len()));
            Err(libc::ERANGE)
        });
        assert_eq!(got, None);
        assert_eq!(biggest.get(), 1 << 20);
        assert!(calls.get() <= 24, "{}", calls.get());
    }

    #[cfg(unix)]
    #[test]
    fn group_lookup_retries_eintr_and_gives_no_name_for_other_errors() {
        let (got, sizes) = group_calls(vec![Err(libc::EINTR), Ok(Some("g".into()))]);
        assert_eq!(got.as_deref(), Some("g"));
        assert_eq!(sizes.len(), 2);
        assert_eq!(group_calls(vec![Ok(None)]).0, None, "no such group");
        assert_eq!(group_calls(vec![Err(libc::ENOENT)]).0, None);
        assert_eq!(group_calls(vec![Err(libc::EIO)]).0, None);
    }

    #[cfg(unix)]
    #[test]
    fn sniff_reads_a_plain_file_but_not_a_fifo_opened_in_its_place() {
        use std::os::unix::fs::OpenOptionsExt;
        let d = tempfile::tempdir().unwrap();
        let plain = d.path().join("p.txt");
        std::fs::write(&plain, "hello").unwrap();
        en(|| {
            let f = std::fs::File::open(&plain).unwrap();
            assert_eq!(sniff(f, 5).as_deref(), Some("Text"));
        });
        let fifo = d.path().join("pipe");
        mkfifo(&fifo);
        // what a swap between the lstat and the open leaves behind
        let f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
            .unwrap();
        assert_eq!(in_time(move || sniff(f, 5)), None);
    }

    // ---- inside the app ----

    mod app {
        use super::*;
        use crate::app::App;
        use ratatui::crossterm::event::KeyModifiers;
        use std::io::Write;
        use tempfile::TempDir;

        const ALT: KeyModifiers = KeyModifiers::ALT;

        fn press(app: &mut App, code: KeyCode, mods: KeyModifiers) {
            app.handle_key(KeyEvent::new(code, mods));
        }

        fn alt_i(app: &mut App) {
            press(app, KeyCode::Char('i'), ALT);
        }

        fn settle(app: &mut App) {
            wait_until("panels loaded", || {
                app.tick();
                app.panels.iter().all(|p| p.loading.is_none())
            });
        }

        fn cursor_to(app: &mut App, name: &str) {
            let i = app.panels[app.active]
                .entries
                .iter()
                .position(|e| e.name == name)
                .unwrap_or_else(|| panic!("no {name}"));
            app.panels[app.active].cursor = i;
        }

        /// Left: `a.txt`, `sub/`; right: empty.
        fn env() -> (TempDir, App) {
            let t = tempfile::tempdir().unwrap();
            let (src, dst) = (t.path().join("src"), t.path().join("dst"));
            std::fs::create_dir(&src).unwrap();
            std::fs::create_dir(&dst).unwrap();
            std::fs::write(src.join("a.txt"), "hi").unwrap();
            std::fs::create_dir(src.join("sub")).unwrap();
            let mut app = App::new(src, dst);
            settle(&mut app);
            (t, app)
        }

        struct Fake {
            release: Arc<std::sync::atomic::AtomicBool>,
            calls: Arc<AtomicUsize>,
            seen: Arc<Mutex<Vec<PathBuf>>>,
        }

        fn install(app: &mut App) -> Fake {
            let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = Arc::new(Mutex::new(Vec::new()));
            let inner = gated(&release, &calls);
            let log = Arc::clone(&seen);
            app.props.collector = Arc::new(move |p: &Path| {
                log.lock().unwrap().push(p.to_path_buf());
                inner(p)
            });
            Fake {
                release,
                calls,
                seen,
            }
        }

        fn display(app: &App) -> Vec<Row> {
            app.props.open.as_ref().unwrap().display_rows()
        }

        #[test]
        fn alt_i_opens_the_popup_at_once_then_the_read_fills_it_in() {
            en(|| {
                let (_t, mut app) = env();
                let fake = install(&mut app);
                cursor_to(&mut app, "a.txt");
                let want = app.active_panel().cwd.join("a.txt");
                alt_i(&mut app);
                let rows = display(&app);
                assert_eq!(get(&rows, "Name"), Some("a.txt"));
                assert_eq!(get(&rows, "Size"), Some("2 bytes"), "from the list");
                assert!(rows.iter().any(|(_, v)| v == "Reading…"), "{rows:?}");
                wait_until("read started", || fake.calls.load(Ordering::SeqCst) == 1);
                assert_eq!(*fake.seen.lock().unwrap(), vec![want]);
                fake.release.store(true, Ordering::SeqCst);
                wait_until("filled in", || {
                    app.tick();
                    !app.props.open.as_ref().unwrap().loading
                });
                let rows = display(&app);
                assert_eq!(get(&rows, "Size"), Some("7 bytes"), "the fake's value");
                assert!(!rows.iter().any(|(_, v)| v == "Reading…"));
            });
        }

        #[test]
        fn alt_enter_opens_it_too() {
            let (_t, mut app) = env();
            install(&mut app);
            cursor_to(&mut app, "a.txt");
            press(&mut app, KeyCode::Enter, ALT);
            assert!(app.props.open.is_some());
        }

        #[test]
        fn it_does_not_open_on_the_parent_entry() {
            let (_t, mut app) = env();
            let fake = install(&mut app);
            cursor_to(&mut app, "..");
            alt_i(&mut app);
            assert!(app.props.open.is_none());
            assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
        }

        #[test]
        fn it_shows_the_cursor_item_not_the_selection() {
            let (_t, mut app) = env();
            let fake = install(&mut app);
            cursor_to(&mut app, "a.txt");
            press(&mut app, KeyCode::Char(' '), KeyModifiers::NONE);
            cursor_to(&mut app, "sub");
            let want = app.active_panel().cwd.join("sub");
            alt_i(&mut app);
            wait_until("read", || fake.calls.load(Ordering::SeqCst) == 1);
            assert_eq!(*fake.seen.lock().unwrap(), vec![want]);
        }

        #[test]
        fn while_open_the_keys_do_not_reach_the_panel() {
            let (_t, mut app) = env();
            install(&mut app);
            cursor_to(&mut app, "a.txt");
            let at = app.active_panel().cursor;
            alt_i(&mut app);
            for code in [KeyCode::Down, KeyCode::Up, KeyCode::PageDown, KeyCode::Tab] {
                press(&mut app, code, KeyModifiers::NONE);
            }
            for code in [KeyCode::F(5), KeyCode::F(8), KeyCode::Char('q')] {
                press(&mut app, code, KeyModifiers::NONE);
            }
            assert!(app.props.open.is_some());
            assert!(app.dialog.is_none());
            assert!(app.running);
            assert_eq!(app.active_panel().cursor, at);
            assert_eq!(app.active, 0);
            press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
            assert!(app.props.open.is_none());
            press(&mut app, KeyCode::Up, KeyModifiers::NONE);
            assert_ne!(app.active_panel().cursor, at, "the panel has its keys back");
        }

        #[test]
        fn the_opening_key_and_enter_close_it_again() {
            let (_t, mut app) = env();
            install(&mut app);
            cursor_to(&mut app, "a.txt");
            alt_i(&mut app);
            alt_i(&mut app);
            assert!(app.props.open.is_none());
            alt_i(&mut app);
            press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(app.props.open.is_none());
            assert!(
                app.dialog.is_none(),
                "Enter closed it, it did not open the item"
            );
        }

        #[test]
        fn a_result_after_closing_or_for_an_older_item_is_dropped() {
            en(|| {
                let (_t, mut app) = env();
                let gate = PathGate::default();
                app.props.collector = gate.collector();
                // a folder's count that says nothing until it is stopped
                app.props.counter = Arc::new(|_, cancel, _| {
                    while !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Ok(())
                });
                cursor_to(&mut app, "a.txt");
                alt_i(&mut app);
                press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
                cursor_to(&mut app, "sub");
                alt_i(&mut app);
                wait_until("both started", || gate.calls() == 2);
                // only the first read finishes
                gate.release("a.txt");
                wait_until("first worker done", || app.props.live_workers() == 1);
                assert!(!app.tick(), "its result changes nothing");
                let open = app.props.open.as_ref().unwrap();
                assert!(open.loading, "the popup for sub is still reading");
                let rows = display(&app);
                assert_eq!(get(&rows, "Name"), Some("sub"));
                // the folder's own count so far, not the file's size
                assert_eq!(get(&rows, "Size"), Some("0 bytes"));
                gate.release("sub");
                wait_until("sub filled in", || {
                    app.tick();
                    !app.props.open.as_ref().unwrap().loading
                });
                assert_eq!(get(&display(&app), "Size"), Some("7 bytes"));
                // and a result with nobody waiting changes nothing
                press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
                app.tick();
                assert!(app.props.open.is_none());
            });
        }

        #[test]
        fn opening_nothing_says_why_and_opening_clears_it() {
            let (_t, mut app) = env();
            install(&mut app);
            cursor_to(&mut app, "..");
            alt_i(&mut app);
            assert!(app.props.open.is_none());
            let said = app.status.clone().unwrap_or_default();
            assert!(said.starts_with("파일이나 폴더에"), "{said}");
            cursor_to(&mut app, "a.txt");
            alt_i(&mut app);
            assert!(app.props.open.is_some());
            assert_eq!(app.status, None);
        }

        fn remote_app(
            respond: impl Fn(&[String]) -> crate::session::CmdOutput + Send + Sync + 'static,
        ) -> (TempDir, App, Arc<crate::testutil::FakeCmd>, Fake) {
            let (t, mut app) = env();
            let fake = install(&mut app);
            let cmd = crate::testutil::FakeCmd::new(respond);
            let sess = crate::testutil::session(Arc::clone(&cmd));
            let mut e = entry("r 한글'q.txt", EntryKind::File);
            e.extra.owner = Some("deploy".into());
            app.panels[0].location = Location::Remote(sess);
            app.panels[0].cwd = PathBuf::from("/srv");
            app.panels[0].entries = vec![e];
            app.panels[0].cursor = 0;
            (t, app, cmd, fake)
        }

        fn stat_out(link: &str) -> crate::session::CmdOutput {
            let parts = [
                "G",
                "81a4",
                "99",
                "1000",
                "1000",
                "3",
                "4242",
                "10",
                "20",
                "30",
                "5",
                "",
                "text/plain",
                "deploy",
                "web",
                link,
            ];
            crate::testutil::ok(&parts.join("\x1f"))
        }

        #[test]
        fn a_remote_panel_shows_the_list_at_once_then_the_server_stat() {
            en(|| {
                let (_t, mut app, cmd, fake) = remote_app(|_| stat_out(""));
                alt_i(&mut app);
                // at once: only what the list knew, and "reading"
                let rows = display(&app);
                assert_eq!(get(&rows, "Path"), Some("/srv/r 한글'q.txt"));
                assert_eq!(get(&rows, "Owner"), Some("deploy"));
                assert!(rows.iter().any(|(_, v)| v == "Reading…"));
                wait_until("server details", || {
                    app.tick();
                    !app.props.open.as_ref().unwrap().loading
                });
                let rows = display(&app);
                assert_eq!(get(&rows, "Inode"), Some("4242"));
                assert_eq!(get(&rows, "Links"), Some("3"));
                assert_eq!(get(&rows, "Owner"), Some("deploy (1000)"));
                assert_eq!(get(&rows, "Group"), Some("web (1000)"));
                assert_eq!(get(&rows, "MIME type"), Some("text/plain"));
                assert_eq!(get(&rows, "Permissions"), Some("0644 (-rw-r--r--)"));
                assert_eq!(get(&rows, "Path"), Some("/srv/r 한글'q.txt"));
                assert!(!rows.iter().any(|(_, v)| v == "Reading…"));
                // one ssh command with the path escaped inside `sh -c`;
                // the local reader was not used
                let log = cmd.log.lock().unwrap();
                assert_eq!(log.len(), 1, "{log:?}");
                let c = log[0].last().unwrap();
                assert!(c.starts_with("sh -c '"), "{c}");
                let q = crate::remote::sh_quote("/srv/r 한글'q.txt".as_bytes());
                let qq = String::from_utf8(crate::remote::sh_quote(&q)).unwrap();
                assert!(c.contains(&qq[1..qq.len() - 1]), "{c}");
                assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
            });
        }

        #[test]
        fn a_failed_remote_stat_keeps_the_list_rows_and_says_why() {
            en(|| {
                let (_t, mut app, _cmd, _fake) = remote_app(|_| crate::session::CmdOutput {
                    code: Some(1),
                    stdout: Vec::new(),
                    stderr: b"stat: cannot stat: No such file or directory\n".to_vec(),
                });
                alt_i(&mut app);
                wait_until("answer", || {
                    app.tick();
                    !app.props.open.as_ref().unwrap().loading
                });
                let rows = display(&app);
                assert_eq!(get(&rows, "Owner"), Some("deploy"), "list rows stay");
                let note = get(&rows, "Note").unwrap();
                assert!(note.contains("No such file or directory"), "{note}");
            });
        }

        #[test]
        fn a_remote_answer_after_closing_is_dropped() {
            en(|| {
                let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let g = Arc::clone(&gate);
                let (_t, mut app, cmd, _fake) = remote_app(move |_| {
                    while !g.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    stat_out("")
                });
                alt_i(&mut app);
                wait_until("asked", || cmd.log.lock().unwrap().len() == 1);
                press(&mut app, KeyCode::Esc, KeyModifiers::NONE);
                app.tick();
                assert!(app.props.open.is_none());
                gate.store(true, Ordering::SeqCst);
                wait_until("worker done", || app.props.live_workers() == 0);
                assert!(!app.tick(), "the answer of a closed popup changes nothing");
                assert!(app.props.open.is_none());
            });
        }

        #[test]
        fn an_archive_panel_uses_the_list_and_never_calls_the_reader() {
            en(|| {
                let t = tempfile::tempdir().unwrap();
                let (src, dst) = (t.path().join("src"), t.path().join("dst"));
                std::fs::create_dir(&src).unwrap();
                std::fs::create_dir(&dst).unwrap();
                let mut w = zip::ZipWriter::new(std::fs::File::create(src.join("a.zip")).unwrap());
                let o = zip::write::SimpleFileOptions::default();
                w.start_file("readme.txt", o).unwrap();
                w.write_all(b"twelve bytes").unwrap();
                w.finish().unwrap();
                let mut app = App::new(src, dst);
                settle(&mut app);
                let fake = install(&mut app);
                cursor_to(&mut app, "a.zip");
                press(&mut app, KeyCode::Enter, KeyModifiers::NONE);
                settle(&mut app);
                assert!(app.panels[0].location.is_archive());
                cursor_to(&mut app, "readme.txt");
                alt_i(&mut app);
                let rows = display(&app);
                assert_eq!(get(&rows, "Name"), Some("readme.txt"));
                assert_eq!(get(&rows, "Size"), Some("12 bytes"));
                assert!(!app.props.open.as_ref().unwrap().loading);
                assert_eq!(fake.calls.load(Ordering::SeqCst), 0);
            });
        }

        #[test]
        fn the_popup_is_drawn_over_the_panels() {
            en(|| {
                let (_t, mut app) = env();
                install(&mut app);
                cursor_to(&mut app, "a.txt");
                alt_i(&mut app);
                let mut term =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
                term.draw(|f| app.draw(f)).unwrap();
                let text: String = term
                    .backend()
                    .buffer()
                    .content()
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                assert!(text.contains("Properties"), "{text}");
                assert!(text.contains("Reading…"));
            });
        }
    }
}
