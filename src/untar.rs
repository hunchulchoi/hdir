//! Windows downloads: the tar stream from the server is unpacked in this
//! process instead of by tar.exe, which turns decomposed (NFD) names into
//! composed ones (HDIR-132) and reads names in the code page. Each name is
//! kept as it was sent, or refused when Windows would read it as another
//! item.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The program name that stands for [`unpack`] in a command line: a pipe
/// whose reading side is `[UNTAR, stage]` is unpacked into `stage` here.
pub const UNTAR: &str = "hdir:untar";

/// Whether one part of a name the server sent is a Windows name that means
/// just that item: no `\`, `:` (a stream of another file), wildcard or
/// control character, no device name such as `CON` or `com1.txt`, and no
/// trailing dot or space (Win32 would drop it).
pub fn windows_part_ok(part: &str) -> bool {
    if part.is_empty() || part.ends_with(['.', ' ']) {
        return false;
    }
    if part
        .chars()
        .any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = part.split('.').next().unwrap_or(part).trim_end();
    let stem = stem.to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|n| {
            matches!(
                n,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    };
    !(matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT"))
}

fn utf8(raw: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(raw).map_err(|_| {
        crate::tr!(
            "이름이 UTF-8이 아니라 Windows에서 받을 수 없음: {}",
            "Cannot receive on Windows, the name is not UTF-8: {}",
            String::from_utf8_lossy(raw)
        )
    })
}

fn bad_name(name: &str) -> String {
    crate::tr!(
        "Windows에서 그대로 만들 수 없는 이름이라 받지 않음: {}",
        "Not received, Windows cannot make this name as it is: {}",
        name
    )
}

/// What an entry name from the stream means here.
#[derive(Debug, PartialEq, Eq)]
enum Named {
    /// The stage itself (`./`).
    Stage,
    /// A path under the stage made of plain Windows names.
    Good(PathBuf),
    /// The first parts of the name, up to the first one Windows cannot make
    /// as it is (not UTF-8, [`windows_part_ok`] fails).
    Bad(Vec<Vec<u8>>),
}

/// The parts of `raw` that mean something: no empty ones, no `.`.
fn parts(raw: &[u8]) -> Vec<&[u8]> {
    raw.split(|&c| c == b'/')
        .filter(|p| !p.is_empty() && *p != b".")
        .collect()
}

/// Sorts an entry name. An error is a name that must fail the whole item:
/// one that starts with `/` (`//host/share` would reach another computer) or
/// leaves the stage (`..`), whatever else is wrong with it.
fn name_of(raw: &[u8]) -> Result<Named, String> {
    let all = parts(raw);
    if raw.starts_with(b"/") || all.contains(&&b".."[..]) {
        return Err(bad_name(&String::from_utf8_lossy(raw)));
    }
    let fine = |p: &&[u8]| std::str::from_utf8(p).is_ok_and(windows_part_ok);
    if let Some(i) = all.iter().position(|p| !fine(p)) {
        return Ok(Named::Bad(all[..=i].iter().map(|p| p.to_vec()).collect()));
    }
    let p: PathBuf = all
        .iter()
        .map(|p| std::str::from_utf8(p).unwrap_or_default())
        .collect();
    Ok(if p.as_os_str().is_empty() {
        Named::Stage
    } else {
        Named::Good(p)
    })
}

/// The entry name `raw` as a path under the stage: `None` for the stage
/// itself (`./`), an error for a name that is not UTF-8, starts with `/`
/// (`//host/share` would reach another computer), leaves the stage (`..`)
/// or is no plain Windows name ([`windows_part_ok`]).
pub fn stage_path(raw: &[u8]) -> Result<Option<PathBuf>, String> {
    match name_of(raw)? {
        Named::Stage => Ok(None),
        Named::Good(p) => Ok(Some(p)),
        Named::Bad(_) => Err(utf8(raw).err().unwrap_or_else(|| bad_name(&lossy(raw)))),
    }
}

fn lossy(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

/// `parts` as a `/`-separated path, for messages.
fn shown(parts: &[impl AsRef<[u8]>]) -> String {
    parts
        .iter()
        .map(|p| lossy(p.as_ref()))
        .collect::<Vec<_>>()
        .join("/")
}

/// The names under which nothing is received: each as its parts, lowercased
/// as Windows folds case.
type LeftOut = std::collections::HashSet<Vec<Vec<u8>>>;

fn fold(parts: &[impl AsRef<[u8]>]) -> Vec<Vec<u8>> {
    parts
        .iter()
        .map(|p| p.as_ref().to_ascii_lowercase())
        .collect()
}

/// Whether the entry `name`, or a folder on its way, was left out.
fn is_left_out(left_out: &LeftOut, name: &[&[u8]]) -> bool {
    if left_out.is_empty() {
        return false;
    }
    let mut at: Vec<Vec<u8>> = Vec::with_capacity(name.len());
    name.iter().any(|p| {
        at.push(p.to_ascii_lowercase());
        left_out.contains(&at)
    })
}

/// `all`, the name of an entry, is left out: it is told, and nothing under
/// it is received.
fn leave(skips: &mut Skips, left_out: &mut LeftOut, all: &[&[u8]], why: Why) {
    skips.items.push(Skipped {
        path: shown(all),
        why,
    });
    left_out.insert(fold(all));
}

/// What a symbolic link `raw` points to, as a relative Windows path (`\`
/// between parts; `..` allowed): an error when it is empty, absolute, has a
/// drive, stream or `\`, or a part Windows would read as another item.
pub fn link_target(raw: &[u8]) -> Result<PathBuf, String> {
    let refused = || {
        crate::tr!(
            "절대 경로나 Windows에서 쓸 수 없는 경로를 가리키는 링크라 받지 않음: -> {}",
            "Not received, the link points to an absolute path or one Windows cannot use: -> {}",
            String::from_utf8_lossy(raw)
        )
    };
    let Ok(to) = std::str::from_utf8(raw) else {
        return Err(refused());
    };
    let parts: Vec<&str> = to.split('/').filter(|p| !p.is_empty()).collect();
    let fine = |p: &&str| matches!(*p, "." | "..") || windows_part_ok(p);
    if to.starts_with('/') || parts.is_empty() || !parts.iter().all(fine) {
        return Err(refused());
    }
    Ok(PathBuf::from(parts.join(std::path::MAIN_SEPARATOR_STR)))
}

/// Whether `p` is `link` or lies under it, case ignored as Windows does.
fn under(p: &Path, link: &Path) -> bool {
    let low = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    low(p).starts_with(&low(link))
}

/// The symbolic link `rel` under `dst` to `target`: a folder link when that
/// is a folder. Every folder on the way must be a real one, made here when
/// missing: a link made before may go by another name (an 8.3 alias such as
/// `LONGLI~1`, or case folding that differs from Rust's) and would lead out.
fn make_link(dst: &Path, rel: &Path, target: &Path) -> io::Result<()> {
    let at = dst.join(rel);
    let mut cur = dst.to_path_buf();
    for part in rel.parent().into_iter().flat_map(Path::components) {
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() && !is_reparse(&m) => {}
            Ok(_) => {
                return Err(io::Error::other(format!(
                    "not a real folder: {}",
                    cur.display()
                )));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::create_dir(&cur)?,
            Err(e) => return Err(e),
        }
    }
    #[cfg(windows)]
    {
        let base = at.parent().unwrap_or(dst);
        if base.join(target).is_dir() {
            std::os::windows::fs::symlink_dir(target, &at)
        } else {
            std::os::windows::fs::symlink_file(target, &at)
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, &at)
    }
}

/// Windows: a junction or other reparse point.
fn is_reparse(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        let _ = m;
        false
    }
}

/// What to tell when the link `rel` could not be made.
fn link_error(rel: &Path, e: &io::Error) -> String {
    // ERROR_PRIVILEGE_NOT_HELD
    if e.raw_os_error() == Some(1314) {
        crate::tr!(
            "{}: 이 Windows 계정은 심볼릭 링크를 만들 수 없어 받지 않음. 설정의 개발자 모드를 켜거나 링크가 없는 폴더를 받으세요",
            "{}: not received, this Windows account cannot make symbolic links. Turn on Developer Mode in Settings, or receive a folder without links",
            rel.display()
        )
    } else {
        crate::tr!(
            "받은 묶음을 풀 수 없음: {}: {e}",
            "Cannot unpack what was received: {}: {e}",
            rel.display()
        )
    }
}

/// Stops reading once `cancel` is set.
struct Cancellable<'a, R> {
    inner: R,
    cancel: &'a AtomicBool,
}

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        self.inner.read(buf)
    }
}

/// Why one entry of the stream was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A name Windows cannot make as it is (or not UTF-8).
    Name,
    /// A link whose target is an absolute path.
    LinkAbsolute,
    /// A link whose target Windows cannot use (drive, `:`, `CON`, ...).
    LinkTarget,
    /// A link that needs the right to make symbolic links (Developer Mode
    /// or administrator), which this account lacks.
    NoLinkRight,
    /// FIFO, device, socket: no such thing on Windows.
    Kind,
    /// A hard link to something that was left out.
    HardLink,
}

impl Why {
    fn text(self) -> String {
        let t = crate::i18n::t;
        match self {
            Why::Name => t("이름을 Windows에서 쓸 수 없음", "name Windows cannot use"),
            Why::LinkAbsolute => t("링크 대상이 절대 경로", "link target is an absolute path"),
            Why::LinkTarget => t(
                "링크 대상을 Windows에서 쓸 수 없음",
                "link target Windows cannot use",
            ),
            Why::NoLinkRight => t(
                "이 계정은 링크를 만들 수 없음 (설정에서 개발자 모드를 켜면 받을 수 있음)",
                "this account cannot make links (turn on Developer Mode in Settings)",
            ),
            Why::Kind => t("Windows에 없는 종류", "a kind Windows does not have"),
            Why::HardLink => t(
                "하드 링크 대상을 받지 못함",
                "the hard link's target was not received",
            ),
        }
        .to_string()
    }
}

/// One entry left out, as a `/`-separated path under the stage. For a
/// folder this stands for everything in it too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub path: String,
    pub why: Why,
}

/// What [`unpack`] left out: the entries that were named, and how many more
/// lay inside folders that were left out.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Skips {
    pub items: Vec<Skipped>,
    pub inside: usize,
}

/// Paths listed in a message.
const LISTED: usize = 5;

/// Start of what the stream's reader prints when it left entries out; the
/// count of them and the warning follow (see [`Skips::to_stdout`]).
const STDOUT_MARK: &str = "hdir:skipped\n";

impl Skips {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.inside == 0
    }

    /// Entries left out, those inside left-out folders included.
    pub fn count(&self) -> usize {
        self.items.len() + self.inside
    }

    /// The reasons, each with its paths (at most [`LISTED`] in all):
    /// `reason: a, b · other reason: c ... and N more`.
    fn list(&self) -> String {
        let mut groups: Vec<(Why, Vec<&str>)> = Vec::new();
        let mut room = LISTED;
        for s in &self.items {
            let at = match groups.iter().position(|(w, _)| *w == s.why) {
                Some(i) => i,
                None => {
                    groups.push((s.why, Vec::new()));
                    groups.len() - 1
                }
            };
            if room > 0 {
                groups[at].1.push(&s.path);
                room -= 1;
            }
        }
        let more = self.count() - (LISTED - room);
        let mut out = groups
            .into_iter()
            .filter(|(_, p)| !p.is_empty())
            .map(|(w, p)| format!("{}: {}", w.text(), p.join(", ")))
            .collect::<Vec<_>>()
            .join(" · ");
        if more > 0 {
            out.push_str(&crate::tr!(" 외 {more}개", " and {more} more"));
        }
        out
    }

    /// The warning for a copy that went on without them; `None` when
    /// nothing was left out.
    pub fn warning(&self) -> Option<String> {
        (!self.is_empty()).then(|| {
            crate::tr!(
                "Windows에서 만들 수 없어 {}개를 건너뜀 - {}",
                "Skipped {} that Windows cannot make - {}",
                self.count(),
                self.list()
            )
        })
    }

    /// The failure when nothing at all of the item could be received.
    fn failure(&self) -> String {
        crate::tr!(
            "Windows에서 만들 수 없어 받지 않음 - {}",
            "Not received, Windows cannot make it - {}",
            self.list()
        )
    }

    /// How a finished unpack tells its skips as a command's stdout (exit
    /// code 0): [`STDOUT_MARK`], [`Skips::count`] on a line of its own, then
    /// the warning. Empty when nothing was left out.
    pub fn to_stdout(&self) -> Vec<u8> {
        self.warning()
            .map(|w| format!("{STDOUT_MARK}{}\n{w}", self.count()).into_bytes())
            .unwrap_or_default()
    }
}

/// What [`Skips::to_stdout`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Left {
    /// Entries left out, those inside left-out folders included: with the
    /// entries that arrived, as many as the sender counted.
    pub count: usize,
    pub warning: String,
}

/// What [`Skips::to_stdout`] wrote, if `stdout` holds it.
pub fn skipped_in(stdout: &[u8]) -> Option<Left> {
    let s = std::str::from_utf8(stdout).ok()?;
    let (count, warning) = s.strip_prefix(STDOUT_MARK)?.split_once('\n')?;
    Some(Left {
        count: count.parse().ok()?,
        warning: warning.to_string(),
    })
}

/// Unpack the tar stream `src` into the folder `dst`, entry by entry: every
/// name checked first ([`stage_path`], [`link_target`]), times kept, a file
/// without write permission made read-only. Symbolic links are made last,
/// and nothing may lie under one, so no write goes through a link; no name
/// or link reaches another computer.
pub fn unpack(src: impl Read, dst: &Path, cancel: &AtomicBool) -> Result<Skips, String> {
    let cancelled = || crate::i18n::t("취소됨", "Cancelled").to_string();
    let failed = |e: io::Error| {
        crate::tr!(
            "받은 묶음을 풀 수 없음: {e}",
            "Cannot unpack what was received: {e}"
        )
    };
    let mut ar = tar::Archive::new(Cancellable { inner: src, cancel });
    ar.set_preserve_mtime(true);
    ar.set_unpack_xattrs(false);
    let entries = ar.entries().map_err(failed)?;
    let refused = |rel: &Path| {
        crate::tr!(
            "링크 아래에 있는 항목이라 받지 않음: {}",
            "Not received, it lies under a link: {}",
            rel.display()
        )
    };
    let mut links: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut dirs: Vec<(PathBuf, u64)> = Vec::new();
    // what is left out, and the names under which nothing is received
    let mut skips = Skips::default();
    let mut left_out = LeftOut::new();
    let mut written = 0usize;
    for e in entries {
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        let mut e = match e {
            Ok(e) => e,
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(cancelled()),
            Err(e) => return Err(failed(e)),
        };
        use tar::EntryType as T;
        let kind = e.header().entry_type();
        if kind == T::XGlobalHeader {
            continue; // pax settings for the whole stream
        }
        let raw = e.path_bytes().into_owned();
        let named = name_of(&raw)?;
        if named == Named::Stage {
            continue;
        }
        let all = parts(&raw);
        if is_left_out(&left_out, &all) {
            skips.inside += 1;
            continue;
        }
        let rel = match named {
            Named::Good(rel) => rel,
            Named::Bad(root) => {
                skips.items.push(Skipped {
                    path: shown(&root),
                    why: Why::Name,
                });
                left_out.insert(fold(&root));
                continue;
            }
            Named::Stage => continue,
        };
        if links.iter().any(|(l, _)| under(&rel, l)) {
            return Err(refused(&rel));
        }
        match kind {
            T::Regular | T::Continuous => {}
            T::Directory => {
                if let Ok(t) = e.header().mtime() {
                    dirs.push((rel.clone(), t));
                }
            }
            T::Symlink => {
                let raw_to = e.link_name_bytes().unwrap_or_default();
                match link_target(&raw_to) {
                    Ok(to) => links.push((rel, to)),
                    Err(_) if raw_to.starts_with(b"/") => {
                        leave(&mut skips, &mut left_out, &all, Why::LinkAbsolute)
                    }
                    Err(_) => leave(&mut skips, &mut left_out, &all, Why::LinkTarget),
                }
                continue;
            }
            T::Link => {
                // a hard link names an item of this same stream
                let to = e.link_name_bytes().unwrap_or_default();
                match name_of(&to)? {
                    Named::Stage => return Err(failed(io::Error::other("a hard link to nothing"))),
                    Named::Bad(_) => {
                        leave(&mut skips, &mut left_out, &all, Why::HardLink);
                        continue;
                    }
                    Named::Good(at) => {
                        if links.iter().any(|(l, _)| under(&at, l)) {
                            return Err(refused(&at));
                        }
                        if is_left_out(&left_out, &parts(&to)) {
                            leave(&mut skips, &mut left_out, &all, Why::HardLink);
                            continue;
                        }
                    }
                }
            }
            _ => {
                leave(&mut skips, &mut left_out, &all, Why::Kind);
                continue;
            }
        }
        match e.unpack_in(dst) {
            Ok(true) => written += 1,
            Ok(false) => {
                return Err(failed(io::Error::other(format!(
                    "outside the folder: {}",
                    rel.display()
                ))));
            }
            Err(_) if cancel.load(Ordering::Relaxed) => return Err(cancelled()),
            Err(e) => return Err(failed(e)),
        }
    }
    for (rel, to) in &links {
        match make_link(dst, rel, to) {
            Ok(()) => written += 1,
            // ERROR_PRIVILEGE_NOT_HELD: this account may not make links
            Err(e) if e.raw_os_error() == Some(1314) => skips.items.push(Skipped {
                path: rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/"),
                why: Why::NoLinkRight,
            }),
            Err(e) => return Err(link_error(rel, &e)),
        }
    }
    // nothing of the item came: that is no success
    if written == 0 && !skips.is_empty() {
        return Err(skips.failure());
    }
    // a folder's time, once nothing more is put in it
    dirs.sort_by_key(|(p, _)| std::cmp::Reverse(p.components().count()));
    for (rel, t) in dirs {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t);
        let _ = open_dir_for_times(&dst.join(rel)).and_then(|f| f.set_modified(t));
    }
    Ok(skips)
}

/// The folder at `path`, opened to set its times.
fn open_dir_for_times(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_WRITE_ATTRIBUTES; FILE_FLAG_BACKUP_SEMANTICS opens a folder,
        // FILE_FLAG_OPEN_REPARSE_POINT a link itself, not what it leads to
        std::fs::OpenOptions::new()
            .access_mode(0x100)
            .custom_flags(0x0200_0000 | 0x0020_0000)
            .open(path)
    }
    #[cfg(unix)]
    {
        std::fs::File::open(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A tar stream of `(name, kind, data or link target)`, names written
    /// as they are (no checks, as a server's tar would).
    fn archive(items: &[(&[u8], tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, kind, data) in items {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(*kind);
            h.set_mode(if *kind == tar::EntryType::Directory {
                0o755
            } else {
                0o644
            });
            h.set_mtime(1_600_000_000);
            let body: &[u8] = if *kind == tar::EntryType::Regular {
                data
            } else {
                b""
            };
            if matches!(*kind, tar::EntryType::Symlink | tar::EntryType::Link) {
                h.as_old_mut().linkname[..data.len()].copy_from_slice(data);
            }
            if name.len() > 99 {
                // GNU long name
                let mut l = tar::Header::new_gnu();
                l.set_entry_type(tar::EntryType::GNULongName);
                l.set_size(name.len() as u64 + 1);
                l.as_old_mut().name[..13].copy_from_slice(b"././@LongLink");
                l.set_cksum();
                out.extend_from_slice(l.as_bytes());
                let mut n = name.to_vec();
                n.push(0);
                n.resize(n.len().div_ceil(512) * 512, 0);
                out.extend_from_slice(&n);
                h.as_old_mut().name[..99].copy_from_slice(&name[..99]);
            } else {
                h.as_old_mut().name[..name.len()].copy_from_slice(name);
            }
            h.set_size(body.len() as u64);
            h.set_cksum();
            out.extend_from_slice(h.as_bytes());
            let mut b = body.to_vec();
            b.resize(b.len().div_ceil(512) * 512, 0);
            out.extend_from_slice(&b);
        }
        out.extend_from_slice(&[0; 1024]);
        out
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    }

    use tar::EntryType as T;

    #[test]
    fn windows_names_that_mean_another_item_are_refused() {
        for ok in [
            "a",
            "한글é.txt",
            "a b",
            ".hidden",
            "cond",
            "COM0",
            "LPT10",
            "x.CON",
        ] {
            assert!(windows_part_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "a.",
            "a ",
            "a:b",
            "a\\b",
            "a*",
            "a?",
            "a|b",
            "a\"b",
            "a<b",
            "a\u{1}",
            "CON",
            "con",
            "Con.txt",
            "nul.tar.gz",
            "AUX",
            "PRN",
            "COM1",
            "lpt9.x",
            "COM¹",
            "CONIN$",
            "con .txt",
        ] {
            assert!(!windows_part_ok(bad), "{bad:?}");
        }
        assert_eq!(stage_path(b"./"), Ok(None));
        assert_eq!(stage_path(b"."), Ok(None));
        let p = stage_path(b"./a//b/./c").unwrap().unwrap();
        assert_eq!(p, Path::new("a").join("b").join("c"));
        for bad in [
            &b"../x"[..],
            b"a/../../x",
            b"a/b:c",
            b"C:/x",
            b"a\\b",
            b"\xff",
            b"/abs/x",
            b"//host/share/x",
            b"//./x/y",
            b"//?/C:/x",
        ] {
            assert!(stage_path(bad).is_err(), "{bad:?}");
        }
        let sep = std::path::MAIN_SEPARATOR_STR;
        assert_eq!(link_target(b"f").unwrap(), Path::new("f"));
        let e = link_target(b"/etc/hostname").unwrap_err();
        assert!(e.contains("-> /etc/hostname"), "{e}");
        assert!(
            !e.contains(&bad_name("/etc/hostname")),
            "a link, not a name: {e}"
        );
        let e = link_target(b"\xff").unwrap_err();
        assert!(e.contains("-> "), "{e}");
        // an item that is only such a link: not received, told with the
        // link's own name and why
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[(b"ln", T::Symlink, b"/etc/hostname")]);
        let e = unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap_err();
        assert!(e.ends_with(": ln"), "{e}");
        assert!(e.contains(&Why::LinkAbsolute.text()), "{e}");
        let up = format!("..{sep}lib{sep}x");
        assert_eq!(link_target(b"../lib//x").unwrap(), Path::new(&up));
        for bad in [
            &b""[..],
            b"/etc/passwd",
            b"//host/share",
            b"\\\\host\\share",
            b"C:/x",
            b"C:x",
            b"a:b",
            b"CON",
            b"\xff",
        ] {
            assert!(link_target(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn names_are_kept_as_they_were_sent() {
        let t = tempfile::tempdir().unwrap();
        let nfd = "\u{1112}\u{1161}\u{11ab}e\u{301}.txt";
        let long = format!("d/{}", "x".repeat(150));
        let a = archive(&[
            (b"./", T::Directory, b""),
            (b"./d/", T::Directory, b""),
            (format!("./{nfd}").as_bytes(), T::Regular, b"nfd"),
            (long.as_bytes(), T::Regular, b"long"),
        ]);
        unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(names(t.path()), ["d", nfd], "not composed");
        assert_eq!(fs::read(t.path().join(nfd)).unwrap(), b"nfd");
        assert_eq!(fs::read(t.path().join(&long)).unwrap(), b"long");
        let m = fs::metadata(t.path().join(nfd))
            .unwrap()
            .modified()
            .unwrap();
        let secs = m.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs, 1_600_000_000, "time kept");
    }

    #[test]
    fn a_hostile_stream_writes_nothing_outside() {
        let base = tempfile::tempdir().unwrap();
        let dst = base.path().join("stage");
        fs::create_dir(&dst).unwrap();
        let outside = base.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let out_s = outside.to_str().unwrap().as_bytes();
        let cases: Vec<Vec<u8>> = vec![
            archive(&[(b"../evil", T::Regular, b"x")]),
            archive(&[(b"a/../../evil", T::Regular, b"x")]),
            archive(&[(b"a:stream", T::Regular, b"x")]),
            archive(&[(b"CON", T::Regular, b"x")]),
            archive(&[(b"dot.", T::Regular, b"x")]),
            archive(&[(b"back\\slash", T::Regular, b"x")]),
            archive(&[(b"fifo", T::Fifo, b"")]),
            // a link out, then a write through it
            archive(&[(b"ln", T::Symlink, out_s), (b"ln/evil", T::Regular, b"x")]),
            archive(&[(b"ln", T::Symlink, b".."), (b"ln/evil", T::Regular, b"x")]),
            // a hard link to something outside
            archive(&[(b"hl", T::Link, b"../outside/x")]),
            // another computer: nothing is even looked up there
            archive(&[(b"hl", T::Link, b"//host/share/x")]),
            archive(&[(b"//host/share/x", T::Regular, b"x")]),
            archive(&[(b"ln", T::Symlink, b"//host/share/d")]),
            archive(&[(b"ln", T::Symlink, b"\\\\host\\share\\d")]),
            // under a link, whatever its case
            archive(&[
                (b"ln2", T::Symlink, b"d"),
                (b"d/", T::Directory, b""),
                (b"LN2/x", T::Regular, b"x"),
            ]),
            archive(&[
                (b"ln3", T::Symlink, b"f"),
                (b"f", T::Regular, b"x"),
                (b"hl", T::Link, b"ln3"),
            ]),
        ];
        for (i, a) in cases.iter().enumerate() {
            let r = unpack(&a[..], &dst, &AtomicBool::new(false));
            assert!(r.is_err(), "case {i}: {r:?}");
            assert!(names(&outside).is_empty(), "case {i}");
            assert!(!base.path().join("evil").exists(), "case {i}");
        }
    }

    /// Whether this account may make symbolic links (always, except on a
    /// Windows without Developer Mode or administrator rights).
    fn can_symlink() -> bool {
        #[cfg(windows)]
        {
            let t = tempfile::tempdir().unwrap();
            match std::os::windows::fs::symlink_dir(t.path(), t.path().join("l")) {
                Ok(()) => true,
                Err(e) if e.raw_os_error() == Some(1314) => false,
                Err(e) => panic!("{e}"),
            }
        }
        #[cfg(unix)]
        true
    }

    #[test]
    fn links_inside_and_hard_links_are_kept() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"s", T::Symlink, b"f"),
            (b"sd", T::Symlink, b"d"),
            (b"d/up", T::Symlink, b"../f"),
            (b"f", T::Regular, b"data"),
            (b"h", T::Link, b"f"),
            (b"d/", T::Directory, b""),
        ]);
        let skips = unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(fs::read(t.path().join("h")).unwrap(), b"data");
        if !can_symlink() {
            // not made, and told as such; the rest arrived
            assert_eq!(skips.items.len(), 3, "{skips:?}");
            assert!(skips.items.iter().all(|s| s.why == Why::NoLinkRight));
            return;
        }
        assert!(skips.is_empty(), "{skips:?}");
        assert_eq!(fs::read_link(t.path().join("s")).unwrap(), Path::new("f"));
        assert_eq!(fs::read(t.path().join("s")).unwrap(), b"data");
        assert!(t.path().join("sd").is_dir(), "a folder link opens as one");
        assert_eq!(fs::read(t.path().join("d").join("up")).unwrap(), b"data");
    }

    /// A link is never made through one made before, whatever name leads
    /// to it.
    #[test]
    fn a_link_is_not_made_through_another_link() {
        let base = tempfile::tempdir().unwrap();
        let dst = base.path().join("stage");
        fs::create_dir(&dst).unwrap();
        let outside = base.path().join("outside");
        fs::create_dir(&outside).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, dst.join("alias")).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_dir(&outside, dst.join("alias")) {
            assert_eq!(e.raw_os_error(), Some(1314), "{e}");
            return;
        }
        let r = make_link(&dst, &Path::new("alias").join("evil"), Path::new("x"));
        assert!(r.is_err(), "{r:?}");
        let r = make_link(
            &dst,
            &Path::new("alias").join("d").join("evil"),
            Path::new("x"),
        );
        assert!(r.is_err(), "{r:?}");
        assert!(names(&outside).is_empty());
        make_link(&dst, &Path::new("new").join("ok"), Path::new("x")).unwrap();
        assert!(fs::symlink_metadata(dst.join("new").join("ok")).is_ok());
    }

    /// Names from pax headers are checked as well, a pax header for the
    /// whole stream is passed over, and folders keep their times.
    #[test]
    fn pax_names_and_folder_times() {
        fn pax(kind: tar::EntryType, recs: &[(&str, &str)]) -> Vec<u8> {
            let mut body = Vec::new();
            for (k, v) in recs {
                let rest = format!(" {k}={v}\n");
                let mut n = rest.len() + 1;
                while format!("{n}{rest}").len() != n {
                    n += 1;
                }
                body.extend_from_slice(format!("{n}{rest}").as_bytes());
            }
            let mut h = tar::Header::new_ustar();
            h.set_entry_type(kind);
            h.set_path("pax").unwrap();
            h.set_size(body.len() as u64);
            h.set_cksum();
            let mut out = h.as_bytes().to_vec();
            body.resize(body.len().div_ceil(512) * 512, 0);
            out.extend_from_slice(&body);
            out
        }
        // one entry without the end of the stream
        let one = |name: &[u8], kind, data: &[u8]| {
            let mut a = archive(&[(name, kind, data)]);
            a.truncate(a.len() - 1024);
            a
        };
        let t = tempfile::tempdir().unwrap();
        let mut a = pax(T::XGlobalHeader, &[("comment", "made on a server")]);
        a.extend(pax(T::XHeader, &[("path", "d/pax-é")]));
        a.extend(one(b"short", T::Regular, b"p"));
        a.extend(archive(&[(b"d/", T::Directory, b"")]));
        unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(names(t.path()), ["d"]);
        assert_eq!(fs::read(t.path().join("d").join("pax-é")).unwrap(), b"p");
        let m = fs::metadata(t.path().join("d"))
            .unwrap()
            .modified()
            .unwrap();
        let secs = m.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs, 1_600_000_000, "the folder's time, after its files");
        let t = tempfile::tempdir().unwrap();
        let mut a = pax(T::XHeader, &[("path", "../evil")]);
        a.extend(archive(&[(b"short", T::Regular, b"p")]));
        assert!(unpack(&a[..], t.path(), &AtomicBool::new(false)).is_err());
        assert!(names(t.path()).is_empty());
    }

    #[test]
    fn no_right_to_make_links_says_what_to_do() {
        let w = link_error(Path::new("d"), &io::Error::from_raw_os_error(1314));
        assert!(
            w.contains("개발자 모드") || w.contains("Developer Mode"),
            "{w}"
        );
        assert!(w.starts_with("d: "), "{w}");
        let w = link_error(
            Path::new("d"),
            &io::Error::from(io::ErrorKind::AlreadyExists),
        );
        assert!(
            !w.contains("개발자 모드") && !w.contains("Developer Mode"),
            "{w}"
        );
    }

    #[test]
    fn esc_stops_it_and_a_short_stream_fails() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[(b"f", T::Regular, b"data")]);
        let r = unpack(&a[..], t.path(), &AtomicBool::new(true));
        assert_eq!(r, Err(crate::i18n::t("취소됨", "Cancelled").to_string()));
        assert!(names(t.path()).is_empty());
        let r = unpack(&a[..600], t.path(), &AtomicBool::new(false));
        assert!(r.is_err(), "{r:?}");
    }

    fn paths(skips: &Skips) -> Vec<(&str, Why)> {
        skips
            .items
            .iter()
            .map(|s| (s.path.as_str(), s.why))
            .collect()
    }

    /// HDIR-139: a name Windows cannot make costs that entry, not the folder.
    #[test]
    fn a_bad_name_is_skipped_and_the_rest_arrives() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"./", T::Directory, b""),
            (b"./d/", T::Directory, b""),
            (b"./d/good.txt", T::Regular, b"g"),
            (b"./d/a:b", T::Regular, b"x"),
            (b"./d/what?.txt", T::Regular, b"x"),
            (b"./d/CON", T::Regular, b"x"),
            (b"./d/trail.", T::Regular, b"x"),
            (b"./d/Icon\r", T::Regular, b"x"),
            (b"./d/\xff\xfe", T::Regular, b"x"),
            (b"./d/sub/", T::Directory, b""),
            ("./d/sub/한글 'x' (1).md".as_bytes(), T::Regular, b"k"),
        ]);
        let skips = unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        let d = t.path().join("d");
        assert_eq!(names(&d), ["good.txt", "sub"]);
        assert_eq!(fs::read(d.join("good.txt")).unwrap(), b"g");
        assert_eq!(
            fs::read(d.join("sub").join("한글 'x' (1).md")).unwrap(),
            b"k"
        );
        let want = ["d/a:b", "d/what?.txt", "d/CON", "d/trail.", "d/Icon\r"];
        let got = paths(&skips);
        for w in want {
            assert!(got.contains(&(w, Why::Name)), "{w}: {got:?}");
        }
        assert_eq!(got.len(), 6, "the non-UTF-8 name too: {got:?}");
        assert_eq!(skips.inside, 0);
        assert_eq!(skips.count(), 6);
    }

    #[test]
    fn what_is_inside_a_skipped_folder_is_counted_not_written() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"d/", T::Directory, b""),
            (b"d/ok", T::Regular, b"o"),
            (b"d/bad:dir/", T::Directory, b""),
            (b"d/bad:dir/x", T::Regular, b"x"),
            (b"d/bad:dir/sub/", T::Directory, b""),
            (b"d/bad:dir/sub/y", T::Regular, b"y"),
            // a name that is fine in itself but lies under a left-out one
            (b"d/bad:dir/sub/z.txt", T::Regular, b"z"),
        ]);
        let skips = unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&t.path().join("d")), ["ok"]);
        assert_eq!(paths(&skips), [("d/bad:dir", Why::Name)]);
        assert_eq!(skips.inside, 4);
        assert_eq!(skips.count(), 5);
    }

    #[test]
    fn an_absolute_link_a_fifo_and_their_hard_links_are_skipped() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"d/", T::Directory, b""),
            (b"d/f", T::Regular, b"f"),
            (b"d/abs", T::Symlink, b"/etc/hostname"),
            (b"d/drive", T::Symlink, b"C:/x"),
            (b"d/abs/under", T::Regular, b"u"),
            (b"d/p", T::Fifo, b""),
            (b"d/hl", T::Link, b"d/p"),
            (b"d/bad:x", T::Regular, b"x"),
            (b"d/hl2", T::Link, b"d/bad:x"),
        ]);
        let skips = unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(names(&t.path().join("d")), ["f"]);
        let got = paths(&skips);
        for w in [
            ("d/abs", Why::LinkAbsolute),
            ("d/drive", Why::LinkTarget),
            ("d/p", Why::Kind),
            ("d/hl", Why::HardLink),
            ("d/bad:x", Why::Name),
            ("d/hl2", Why::HardLink),
        ] {
            assert!(got.contains(&w), "{w:?}: {got:?}");
        }
        assert_eq!(skips.inside, 1, "under the skipped link");
        let w = skips.warning().unwrap();
        assert!(w.contains("d/abs") && w.contains("d/p"), "{w}");
    }

    /// HDIR-140: where the account may not make links they are skipped with
    /// that reason; where it may, they are made.
    #[test]
    fn links_without_the_right_are_skipped_with_its_reason() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"d/", T::Directory, b""),
            (b"d/f", T::Regular, b"data"),
            (b"d/ln", T::Symlink, b"f"),
            (b"d/dangling", T::Symlink, b"nothing"),
            (b"d/dir/", T::Directory, b""),
            (b"d/dir/up", T::Symlink, b"../f"),
        ]);
        let skips = unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        let d = t.path().join("d");
        assert_eq!(fs::read(d.join("f")).unwrap(), b"data");
        assert!(d.join("dir").is_dir());
        if can_symlink() {
            assert!(skips.is_empty(), "{skips:?}");
            assert_eq!(fs::read(d.join("ln")).unwrap(), b"data");
            assert!(fs::symlink_metadata(d.join("dangling")).is_ok());
        } else {
            let got = paths(&skips);
            assert_eq!(got.len(), 3, "{got:?}");
            assert!(got.iter().all(|(_, w)| *w == Why::NoLinkRight), "{got:?}");
            assert!(got.contains(&("d/dir/up", Why::NoLinkRight)));
            assert_eq!(names(&d), ["dir", "f"]);
            let w = skips.warning().unwrap();
            assert!(w.contains("d/ln") && w.contains("3"), "{w}");
        }
    }

    /// A hostile or broken stream still fails the whole item, even after
    /// good entries.
    #[test]
    fn what_is_hostile_or_broken_still_fails_the_item() {
        let ok: (&[u8], tar::EntryType, &[u8]) = (b"ok", T::Regular, b"fine");
        let cases: Vec<Vec<u8>> = vec![
            archive(&[ok, (b"/abs/x", T::Regular, b"x")]),
            archive(&[ok, (b"//host/share/x", T::Regular, b"x")]),
            archive(&[ok, (b"../x", T::Regular, b"x")]),
            archive(&[ok, (b"a:b/../../x", T::Regular, b"x")]),
            archive(&[ok, (b"hl", T::Link, b"../outside/x")]),
            archive(&[ok, (b"hl", T::Link, b"/etc/hostname")]),
            archive(&[
                ok,
                (b"ln", T::Symlink, b".."),
                (b"ln/evil", T::Regular, b"x"),
            ]),
            archive(&[
                ok,
                (b"ln2", T::Symlink, b"ok"),
                (b"LN2/x", T::Regular, b"x"),
            ]),
        ];
        for (i, a) in cases.iter().enumerate() {
            let t = tempfile::tempdir().unwrap();
            let r = unpack(&a[..], t.path(), &AtomicBool::new(false));
            assert!(r.is_err(), "case {i}: {r:?}");
        }
        // cut short in the middle of a file, after a skipped name
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"what?", T::Regular, b"x"),
            (b"big", T::Regular, &[7u8; 2000]),
        ]);
        let r = unpack(&a[..1536 + 100], t.path(), &AtomicBool::new(false));
        assert!(r.is_err(), "{r:?}");
        // Esc after good entries
        let r = unpack(&archive(&[ok])[..], t.path(), &AtomicBool::new(true));
        assert_eq!(r, Err(crate::i18n::t("취소됨", "Cancelled").to_string()));
    }

    /// Nothing of the item arrived: not a silent success.
    #[test]
    fn an_item_that_is_skipped_as_a_whole_fails_with_the_reason() {
        let one = |items: &[(&[u8], tar::EntryType, &[u8])]| {
            let t = tempfile::tempdir().unwrap();
            let r = unpack(&archive(items)[..], t.path(), &AtomicBool::new(false));
            assert!(names(t.path()).is_empty());
            r.unwrap_err()
        };
        let e = one(&[(b"what?.txt", T::Regular, b"x")]);
        assert!(e.contains("what?.txt"), "{e}");
        let e = one(&[
            (b"bad:dir/", T::Directory, b""),
            (b"bad:dir/x", T::Regular, b"x"),
        ]);
        assert!(e.contains("bad:dir"), "{e}");
        let e = one(&[(b"abs", T::Symlink, b"/etc/hostname")]);
        assert!(e.contains("abs"), "{e}");
        let e = one(&[(b"./", T::Directory, b""), (b"p", T::Fifo, b"")]);
        assert!(e.contains('p'), "{e}");
    }

    #[test]
    fn skips_are_told_briefly_and_survive_a_command_output() {
        let none = Skips::default();
        assert_eq!((none.warning(), none.to_stdout()), (None, Vec::new()));
        assert_eq!(skipped_in(b""), None);
        assert_eq!(skipped_in(b"some other output\n"), None);
        let many = Skips {
            items: (0..8)
                .map(|i| Skipped {
                    path: format!("d/p{i}"),
                    why: if i % 2 == 0 { Why::Name } else { Why::Kind },
                })
                .collect(),
            inside: 4,
        };
        let w = many.warning().unwrap();
        assert!(w.contains("12"), "all counted: {w}");
        for i in 0..5 {
            assert!(w.contains(&format!("d/p{i}")), "{w}");
        }
        assert!(!w.contains("d/p5"), "only a few listed: {w}");
        assert!(w.contains("7"), "and the rest: {w}");
        let left = skipped_in(&many.to_stdout()).unwrap();
        assert_eq!((left.count, left.warning), (12, w));
        // the count comes before the warning, whatever the warning holds
        assert_eq!(skipped_in(b"hdir:skipped\n3\nline\nmore").unwrap().count, 3);
        assert_eq!(skipped_in(b"hdir:skipped\nmany\nw"), None);
    }

    /// Left-out names are matched by whole parts, case ignored.
    #[test]
    fn a_left_out_folder_hides_what_is_under_it_by_whole_parts() {
        let t = tempfile::tempdir().unwrap();
        let a = archive(&[
            (b"d/", T::Directory, b""),
            (b"d/Bad:Dir/", T::Directory, b""),
            (b"d/bad:dir/x", T::Regular, b"x"),
            (b"d/BAD:DIR/sub/y", T::Regular, b"y"),
            // a link left out, and a sibling that only starts with its name
            (b"d/a", T::Symlink, b"/etc/hostname"),
            (b"d/ab/", T::Directory, b""),
            (b"d/ab/x", T::Regular, b"ab"),
            (b"d/A/x", T::Regular, b"under a"),
            (b"d/hl", T::Link, b"d/ab/x"),
            (b"d/hl2", T::Link, b"d/BAD:DIR/sub/y"),
        ]);
        let skips = unpack(&a[..], t.path(), &AtomicBool::new(false)).unwrap();
        let d = t.path().join("d");
        assert_eq!(names(&d), ["ab", "hl"]);
        assert_eq!(fs::read(d.join("ab").join("x")).unwrap(), b"ab");
        let got = paths(&skips);
        assert_eq!(
            got,
            [
                ("d/Bad:Dir", Why::Name),
                ("d/a", Why::LinkAbsolute),
                ("d/hl2", Why::HardLink)
            ]
        );
        assert_eq!(skips.inside, 3, "x, sub/y and A/x");
    }
}
