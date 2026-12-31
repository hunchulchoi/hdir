//! Local and remote (SSH) I/O for the shared server/folder wiki.
//!
//! Invariants:
//! - Remote TOC scan uses NUL-delimited `find` output after `cd -P` into
//!   `wiki_dir` (so a symlinked `wiki_dir` works, filenames with newlines never
//!   corrupt records, missing `wiki_dir` yields an empty index quietly,
//!   unreadable `wiki_dir` reports `Denied`, partial subfolder failures keep
//!   what was found, and >2,000 pages sets `truncated = true`).
//! - Local reads use `cloud::Asks::UNBIDDEN` and regular-file `take(limit + 1)`
//!   so cloud placeholders are never downloaded and FIFOs never block.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::checksum::Sha256;
use crate::cloud::{Asks, Refused, open_here};
use crate::dircmp::NameRule;
use crate::i18n::t;
use crate::platform::remote_bytes;
use crate::remote::{RemoteOs, sh_quote};
use crate::session::RemoteSession;
use crate::temp_copy::Held;
use crate::wiki::{
    MAX_SCAN_DEPTH, MAX_WIKI_BYTES, MAX_WIKI_PAGES, WikiDoc, WikiIndex, rel_to_folder,
};

/// Cap on raw stdout bytes accepted from a remote TOC `find` (`2 MiB`).
const REMOTE_SCAN_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Short timeout for remote wiki TOC scans and page reads (never holds slots
/// for `TRANSFER_TIMEOUT = 6h`).
pub const WIKI_REMOTE_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for remote wiki page writes and deletes (HDIR-498).
pub const WIKI_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const EXIT_NOT_DIR: i32 = 21;
const EXIT_DENIED: i32 = 22;
const EXIT_FILE_MISSING: i32 = 23;
const EXIT_BROKEN_LINK: i32 = 24;
const EXIT_NOT_REGULAR: i32 = 25;
const EXIT_SYMLINK: i32 = 26;
pub const EXIT_TOO_LARGE: i32 = 27;
pub const EXIT_WORLD_WRITABLE: i32 = 28;
pub const EXIT_UNSAFE_PARENT: i32 = 29;
pub const EXIT_DIR_NOT_ALLOWED: i32 = 30;
pub const EXIT_WIKI_DIR_MISSING: i32 = 31;
pub const EXIT_HAS_ACL: i32 = 32;
pub const EXIT_STICKY_OTHER_OWNER: i32 = 33;
pub const EXIT_GROUP: i32 = 34;
pub const EXIT_CHANGED: i32 = 35;
pub const EXIT_EXISTS: i32 = 36;
pub const EXIT_SIZE: i32 = 37;
pub const EXIT_IS_DIR: i32 = 38;
pub const EXIT_NO_SAFE_MV: i32 = 39;
pub const EXIT_CHANGED_AFTER_SAVE: i32 = 40;

/// Result of scanning `wiki_dir` for `.md` pages.
#[derive(Debug, Clone)]
pub enum ScanOutcome {
    /// Scanned (or `wiki_dir` does not exist -> empty index, no error).
    Ready(WikiIndex),
    /// `wiki_dir` could not be accessed (e.g. permission denied, broken link,
    /// not a directory, or connection error).
    Denied(String),
}

/// Result of reading a single wiki Markdown document.
#[derive(Debug, Clone)]
pub enum ReadOutcome {
    Doc(Arc<WikiDoc>),
    Missing,
    Error(String),
}

/// Format a remote `wiki_dir` path expression for POSIX `sh`, expanding a
/// leading `~/` to `"$HOME"/...` and quoting everything else via [`sh_quote`].
pub fn quote_remote_wiki_dir(wiki_dir: &[u8]) -> Vec<u8> {
    if wiki_dir == b"~" {
        return b"\"$HOME\"".to_vec();
    }
    if let Some(rest) = wiki_dir.strip_prefix(b"~/") {
        let mut out = b"\"$HOME\"/".to_vec();
        out.extend_from_slice(&sh_quote(rest));
        return out;
    }
    sh_quote(wiki_dir)
}

/// Build the remote POSIX shell script that scans `wiki_dir` with NUL-delimited
/// output (`-print0`).
///
/// - Missing `wiki_dir`: exits 0 with empty stdout.
/// - Broken link / non-directory at `wiki_dir`: exits 21.
/// - Permission denied on `wiki_dir` or its parent: exits 22.
/// - Symlinked `wiki_dir`: `cd -P -- "$d"` follows it cleanly.
pub fn remote_scan_cmd(wiki_dir: &[u8]) -> Vec<u8> {
    let quoted = quote_remote_wiki_dir(wiki_dir);
    // Depth relative to `wiki_dir`: `./index.md` is depth 1;
    // `./pages/a1/.../a12.md` is depth `1 + MAX_SCAN_DEPTH`.
    let max_depth = MAX_SCAN_DEPTH + 1;
    let mut script = Vec::with_capacity(quoted.len() + 380);
    script.extend_from_slice(b"unset CDPATH; LC_ALL=C; d=");
    script.extend_from_slice(&quoted);
    script.extend_from_slice(
        format!(
            "; if [ ! -d \"$d\" ]; then \
if [ -e \"$d\" ] || [ -L \"$d\" ]; then echo 'Not a directory' >&2; exit {EXIT_NOT_DIR}; fi; \
err=$(ls -ld -- \"$d\" 2>&1); \
case \"$err\" in *'Permission denied'*|*'Operation not permitted'*) printf '%s\\n' \"$err\" >&2; exit {EXIT_DENIED} ;; *) exit 0 ;; esac; \
fi; \
cd -P -- \"$d\" || exit {EXIT_DENIED}; \
ls . >/dev/null || exit {EXIT_DENIED}; \
find . -maxdepth {max_depth} -type f -name '*.md' -print0 | head -c {REMOTE_SCAN_MAX_BYTES}"
        )
        .as_bytes(),
    );
    script
}

/// Build the remote POSIX shell script that reads up to `MAX_WIKI_BYTES + 1`
/// bytes of a regular file `<wiki_dir>/<rel_file>`, refusing symlinks anywhere
/// below `wiki_dir` (while `wiki_dir` itself may be a symlink, matching scan).
pub fn remote_read_cmd(wiki_dir: &[u8], rel_file: &Path) -> Vec<u8> {
    let quoted_dir = quote_remote_wiki_dir(wiki_dir);
    let rel_str = rel_file.to_string_lossy().replace('\\', "/");
    let cap = MAX_WIKI_BYTES + 1;
    let mut script = Vec::with_capacity(quoted_dir.len() + rel_str.len() * 2 + 340);
    script.extend_from_slice(b"unset CDPATH; LC_ALL=C; d=");
    script.extend_from_slice(&quoted_dir);
    script.extend_from_slice(format!("; cd -P -- \"$d\" || exit {EXIT_DENIED}").as_bytes());
    let mut prefix = String::new();
    for comp in rel_str.split('/').filter(|s| !s.is_empty()) {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(comp);
        let q = sh_quote(prefix.as_bytes());
        script.extend_from_slice(b"; if [ -L ");
        script.extend_from_slice(&q);
        script.extend_from_slice(format!(" ]; then exit {EXIT_SYMLINK}; fi").as_bytes());
    }
    let quoted_rel = sh_quote(rel_str.as_bytes());
    script.extend_from_slice(b"; f=");
    script.extend_from_slice(&quoted_rel);
    script.extend_from_slice(
        format!(
            "; if [ ! -e \"$f\" ]; then \
if [ -L \"$f\" ]; then exit {EXIT_BROKEN_LINK}; fi; \
exit {EXIT_FILE_MISSING}; \
fi; \
if [ ! -f \"$f\" ]; then exit {EXIT_NOT_REGULAR}; fi; \
head -c {cap} -- \"$f\""
        )
        .as_bytes(),
    );
    script
}

fn first_stderr_line(stderr: &[u8], fallback: &str) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(fallback);
    crate::dialog::clean(line)
}

/// Parse the output of [`remote_scan_cmd`] into a [`ScanOutcome`].
pub fn parse_remote_scan(code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> ScanOutcome {
    let hit_byte_cap = stdout.len() >= REMOTE_SCAN_MAX_BYTES;
    match code {
        Some(EXIT_NOT_DIR) => {
            return ScanOutcome::Denied(first_stderr_line(
                stderr,
                t("위키 경로가 폴더가 아님", "Wiki path is not a directory"),
            ));
        }
        Some(EXIT_DENIED) => {
            return ScanOutcome::Denied(first_stderr_line(
                stderr,
                t(
                    "위키 폴더 접근 권한 없음",
                    "Permission denied on wiki folder",
                ),
            ));
        }
        Some(0) => {}
        // POSIX `sh` returns `head`'s exit status (0) for `find ... | head -c`,
        // so 141 and 1 do not come from `remote_scan_cmd` itself; kept for
        // `pipefail` shells or callers invoking `find` directly.
        Some(141) if hit_byte_cap => {}
        Some(1) if !stdout.is_empty() => {}
        _ => {
            return ScanOutcome::Denied(first_stderr_line(
                stderr,
                t(
                    "원격 위키 목록을 읽지 못함",
                    "Could not read remote wiki index",
                ),
            ));
        }
    }
    // If capped mid-record by `head -c`, drop the trailing partial record
    // without a NUL terminator so a half-path is never indexed.
    let slice = if hit_byte_cap && stdout.last() != Some(&0) {
        match stdout.iter().rposition(|&b| b == 0) {
            Some(pos) => &stdout[..=pos],
            None => &[][..],
        }
    } else {
        stdout
    };

    let mut rel_files = Vec::new();
    let mut truncated = hit_byte_cap;
    for rec in slice.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Ok(s) = std::str::from_utf8(rec) else {
            continue;
        };
        let rel_str = s.strip_prefix("./").unwrap_or(s);
        let rel = PathBuf::from(rel_str);
        if rel_to_folder(&rel, false).is_some() {
            if rel_files.len() >= MAX_WIKI_PAGES {
                truncated = true;
                break;
            }
            rel_files.push(rel);
        }
    }

    let mut idx = WikiIndex::from_rel_files(rel_files, false, NameRule::EXACT);
    idx.truncated = truncated;
    let err_lines = String::from_utf8_lossy(stderr)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    if err_lines > 0 || (code != Some(0) && !hit_byte_cap) {
        idx.scan_errors = err_lines.max(1);
    }
    ScanOutcome::Ready(idx)
}

/// Scan `wiki_dir` on a remote server over `session`.
pub fn scan_remote(session: &RemoteSession, wiki_dir: &Path, cancel: &AtomicBool) -> ScanOutcome {
    if session.is_sftp() {
        return crate::wiki_sftp::scan(session, wiki_dir, cancel);
    }
    let cmd = remote_scan_cmd(&remote_bytes(wiki_dir.as_os_str()));
    match session.exec_cancellable_within_quiet(&cmd, WIKI_REMOTE_TIMEOUT, cancel) {
        Ok(out) => parse_remote_scan(out.code, &out.stdout, &out.stderr),
        Err(e) => ScanOutcome::Denied(crate::dialog::clean(&e.message())),
    }
}

/// Decode raw file bytes (capped at `MAX_WIKI_BYTES + 1`) into a [`ReadOutcome`].
pub fn decode_doc_bytes(bytes: &[u8]) -> ReadOutcome {
    // (what some Windows programs write)
    if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
        return not_utf8("UTF-16");
    }
    let probe_len = bytes.len().min(8192);
    if bytes[..probe_len].contains(&0) {
        return ReadOutcome::Error(t("바이너리 파일", "Binary file").to_string());
    }
    let truncated = bytes.len() > MAX_WIKI_BYTES;
    let slice = if truncated {
        let mut end = MAX_WIKI_BYTES;
        // Avoid splitting a multi-byte UTF-8 sequence at the cap boundary.
        while end > 0 && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
            end -= 1;
        }
        &bytes[..end]
    } else {
        bytes
    };
    let slice = slice.strip_prefix(b"\xef\xbb\xbf").unwrap_or(slice);
    let text = String::from_utf8_lossy(slice);
    ReadOutcome::Doc(Arc::new(WikiDoc::parse(&text, truncated)))
}

/// [`decode_doc_bytes`] for a page that Windows programs may have written: one
/// in the code page of the computer is told instead of shown.
pub(crate) fn decode_windows_doc(bytes: &[u8]) -> ReadOutcome {
    let kept = &bytes[..bytes.len().min(MAX_WIKI_BYTES)];
    // (a damaged character or two is no reason to hide the page; one that the
    // limit cuts is no fault)
    let odd = kept
        .utf8_chunks()
        .filter(|c| !c.invalid().is_empty())
        .count();
    let utf16 = bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff");
    if odd > 3 && !utf16 {
        return not_utf8(t("UTF-8이 아님", "not UTF-8"));
    }
    decode_doc_bytes(bytes)
}

fn not_utf8(what: &str) -> ReadOutcome {
    ReadOutcome::Error(crate::tr!(
        "문자 인코딩을 읽을 수 없음({what}): UTF-8로 저장하세요",
        "The text encoding cannot be read ({what}): save the page as UTF-8"
    ))
}

/// Read one wiki page from a remote server over `session`.
pub fn read_remote(
    session: &RemoteSession,
    wiki_dir: &Path,
    rel_file: &Path,
    cancel: &AtomicBool,
) -> ReadOutcome {
    if session.is_sftp() {
        return crate::wiki_sftp::read(session, wiki_dir, rel_file, cancel);
    }
    let cmd = remote_read_cmd(&remote_bytes(wiki_dir.as_os_str()), rel_file);
    let out = match session.exec_cancellable_within_quiet(&cmd, WIKI_REMOTE_TIMEOUT, cancel) {
        Ok(o) => o,
        Err(e) => return ReadOutcome::Error(crate::dialog::clean(&e.message())),
    };
    match out.code {
        Some(0) => decode_doc_bytes(&out.stdout),
        Some(EXIT_FILE_MISSING) => ReadOutcome::Missing,
        Some(EXIT_BROKEN_LINK) => ReadOutcome::Error(t("깨진 링크", "Broken link").to_string()),
        Some(EXIT_NOT_REGULAR) => {
            ReadOutcome::Error(t("일반 파일이 아님", "Not a regular file").to_string())
        }
        Some(EXIT_SYMLINK) => ReadOutcome::Error(
            t(
                "위키 안의 심볼릭 링크는 읽지 않음",
                "Symlinks inside wiki are not read",
            )
            .to_string(),
        ),
        c => ReadOutcome::Error(first_stderr_line(
            &out.stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
        )),
    }
}

/// Scan a local `wiki_dir` on disk without following symlinks inside `pages/`.
pub fn scan_local(wiki_dir: &Path) -> ScanOutcome {
    scan_local_with(wiki_dir, cfg!(windows), NameRule::platform())
}

pub fn scan_local_with(wiki_dir: &Path, windows: bool, names: NameRule) -> ScanOutcome {
    match fs::metadata(wiki_dir) {
        Ok(m) => {
            if !m.is_dir() {
                return ScanOutcome::Denied(
                    t("위키 경로가 폴더가 아님", "Wiki path is not a directory").to_string(),
                );
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::symlink_metadata(wiki_dir).is_ok() {
                return ScanOutcome::Denied(t("깨진 링크", "Broken link").to_string());
            }
            return ScanOutcome::Ready(WikiIndex::new(windows, names));
        }
        Err(e) => return ScanOutcome::Denied(crate::dialog::clean(&e.to_string())),
    }

    // Verify the root `wiki_dir` itself can be listed; otherwise report Denied.
    if let Err(e) = fs::read_dir(wiki_dir) {
        return ScanOutcome::Denied(crate::dialog::clean(&e.to_string()));
    }

    let mut rel_files: Vec<PathBuf> = Vec::new();
    let mut truncated = false;
    let mut scan_errors = 0usize;

    // 1. Root `index.md` (regular file only, no symlink inside `wiki_dir`).
    let root_index = wiki_dir.join("index.md");
    if let Ok(ft) = fs::symlink_metadata(&root_index).map(|m| m.file_type())
        && ft.is_file()
    {
        rel_files.push(PathBuf::from("index.md"));
    }

    // 2. Recursive walk of `pages/` up to `MAX_SCAN_DEPTH`.
    let pages_dir = wiki_dir.join("pages");
    match fs::symlink_metadata(&pages_dir) {
        Ok(m) if m.file_type().is_dir() => {
            walk_pages_dir(
                &pages_dir,
                "pages",
                1,
                windows,
                &mut rel_files,
                &mut truncated,
                &mut scan_errors,
            );
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => scan_errors += 1,
    }

    let mut idx = WikiIndex::from_rel_files(rel_files, windows, names);
    idx.truncated = truncated;
    idx.scan_errors = scan_errors;
    ScanOutcome::Ready(idx)
}

fn walk_pages_dir(
    dir: &Path,
    rel_prefix: &str,
    depth: usize,
    windows: bool,
    rel_files: &mut Vec<PathBuf>,
    truncated: &mut bool,
    scan_errors: &mut usize,
) {
    if depth > MAX_SCAN_DEPTH || *truncated {
        return;
    }
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => {
            *scan_errors += 1;
            return;
        }
    };
    let mut subdirs = Vec::new();
    for entry in rd {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                *scan_errors += 1;
                continue;
            }
        };
        let ft = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => {
                *scan_errors += 1;
                continue;
            }
        };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let child_rel = format!("{rel_prefix}/{name}");
        if ft.is_dir() {
            if depth < MAX_SCAN_DEPTH {
                subdirs.push((entry.path(), child_rel));
            }
        } else if ft.is_file() && name.ends_with(".md") {
            let rel_path = PathBuf::from(&child_rel);
            if rel_to_folder(&rel_path, windows).is_some() {
                if rel_files.len() >= MAX_WIKI_PAGES {
                    *truncated = true;
                    return;
                }
                rel_files.push(rel_path);
            }
        }
    }
    subdirs.sort_by(|a, b| a.1.cmp(&b.1));
    for (sub_path, sub_rel) in subdirs {
        if *truncated {
            break;
        }
        walk_pages_dir(
            &sub_path,
            &sub_rel,
            depth + 1,
            windows,
            rel_files,
            truncated,
            scan_errors,
        );
    }
}

/// Read one wiki page from local disk without blocking on FIFOs or downloading
/// cloud placeholders (`Asks::UNBIDDEN`), refusing symlinks anywhere below
/// `wiki_dir` (while `wiki_dir` itself may be a symlink, matching scan).
pub fn read_local(wiki_dir: &Path, rel_file: &Path) -> ReadOutcome {
    let mut cur = wiki_dir.to_path_buf();
    for comp in rel_file.components() {
        let std::path::Component::Normal(part) = comp else {
            return ReadOutcome::Error(t("잘못된 위키 경로", "Invalid wiki path").to_string());
        };
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(m) if m.file_type().is_symlink() => {
                return ReadOutcome::Error(
                    t(
                        "위키 안의 심볼릭 링크는 읽지 않음",
                        "Symlinks inside wiki are not read",
                    )
                    .to_string(),
                );
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return ReadOutcome::Missing,
            Err(e) => return ReadOutcome::Error(crate::dialog::clean(&e.to_string())),
        }
    }
    let full = cur;
    let (file, _) = match open_here(&full, &Asks::UNBIDDEN) {
        Ok(opened) => opened,
        Err(Refused::Io(e)) if e.kind() == io::ErrorKind::NotFound => return ReadOutcome::Missing,
        Err(Refused::Io(e)) => return ReadOutcome::Error(crate::dialog::clean(&e.to_string())),
        Err(Refused::NotRegular) => {
            return ReadOutcome::Error(t("일반 파일이 아님", "Not a regular file").to_string());
        }
        Err(Refused::NotDownloaded) => {
            return ReadOutcome::Error(crate::cloud::not_downloaded_note(false));
        }
    };
    let mut bytes = Vec::new();
    if let Err(e) = file.take(MAX_WIKI_BYTES as u64 + 1).read_to_end(&mut bytes) {
        return ReadOutcome::Error(crate::dialog::clean(&e.to_string()));
    }
    decode_doc_bytes(&bytes)
}

// --- HDIR-498: wiki write, read-for-edit, and delete helpers ---

/// Optimistic concurrency stamp for a wiki page (HDIR-498).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WikiStamp {
    /// Target page must not exist yet (create-only).
    MustNotExist,
    /// Target page must still match this stamp (remote `stat + cksum` without
    /// `-L`, or local `len:sha256`).
    Existing(Vec<u8>),
}

/// Raw UTF-8 wiki page bytes and stamp fetched for external editing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiEditPayload {
    pub bytes: Vec<u8>,
    pub stamp: WikiStamp,
}

/// Structured error from wiki write, read-for-edit, or delete operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WikiWriteError {
    Conflict(String),
    MissingWikiDir(String),
    Permission(String),
    Unsafe(String),
    TooLarge(String),
    InvalidUtf8(String),
    HasAcl(String),
    StickyOtherOwner(String),
    MissingPage(String),
    Other(String),
}

impl WikiWriteError {
    pub fn message(&self) -> &str {
        match self {
            Self::Conflict(s)
            | Self::MissingWikiDir(s)
            | Self::Permission(s)
            | Self::Unsafe(s)
            | Self::TooLarge(s)
            | Self::InvalidUtf8(s)
            | Self::HasAcl(s)
            | Self::StickyOtherOwner(s)
            | Self::MissingPage(s)
            | Self::Other(s) => s,
        }
    }
}

/// Quote a path as POSIX shell single-quoted bytes for remote `sh` commands.
pub fn sh_quote_path(path: &Path) -> Vec<u8> {
    quote_remote_wiki_dir(&remote_bytes(path.as_os_str()))
}

/// Administrator setup command shown when a server's `wiki_dir` does not exist
/// yet (servers never auto-create `wiki_dir`).
pub fn admin_mkdir_hint(wiki_dir: &Path) -> String {
    let quoted =
        String::from_utf8_lossy(&sh_quote(&remote_bytes(wiki_dir.as_os_str()))).into_owned();
    format!("sudo install -d -m 2775 -g <group> {quoted}")
}

/// Validate that candidate wiki page bytes are valid UTF-8 without NULs and
/// within `MAX_WIKI_BYTES` (256 KiB).
pub fn validate_wiki_write_bytes(bytes: &[u8]) -> Result<(), WikiWriteError> {
    if bytes.len() > MAX_WIKI_BYTES {
        return Err(WikiWriteError::TooLarge(
            t(
                "위키 문서는 256 KiB를 넘을 수 없습니다.",
                "Wiki page cannot exceed 256 KiB.",
            )
            .to_string(),
        ));
    }
    if bytes.contains(&0) || std::str::from_utf8(bytes).is_err() {
        return Err(WikiWriteError::InvalidUtf8(
            t(
                "위키 문서는 올바른 UTF-8 텍스트여야 합니다.",
                "Wiki page must be valid UTF-8 text.",
            )
            .to_string(),
        ));
    }
    Ok(())
}

/// Compute the local optimistic concurrency stamp (`<len>:<sha256-hex>`) for
/// raw wiki page bytes.
pub fn local_wiki_stamp(bytes: &[u8]) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut out = format!("{}:", bytes.len());
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out.into_bytes()
}

/// Create a persistent private (`0700` dir, `0600` file) local draft copy in
/// `std::env::temp_dir()` that survives crashes and hdir exit (no `TempDir`
/// dropped on unwind). On Windows it is closed to other users, too, where a
/// folder can be, and stays in its place while the returned hold lives. Returns
/// `(draft_dir, draft_file, hold)`.
pub fn create_wiki_draft(
    slug: &str,
    bytes: &[u8],
) -> Result<(PathBuf, PathBuf, Held), WikiWriteError> {
    create_wiki_draft_in(&std::env::temp_dir(), slug, bytes)
}

/// Same as [`create_wiki_draft`] rooted in `base_dir` (used by tests so they
/// never write into the real system temp folder).
/// When run as root in a user-owned folder (e.g. under user's `$HOME` or
/// `$TMPDIR`), hands ownership of both the draft directory and file to the
/// folder's owner via [`crate::platform::Heir`].
pub fn create_wiki_draft_in(
    base_dir: &Path,
    slug: &str,
    bytes: &[u8],
) -> Result<(PathBuf, PathBuf, Held), WikiWriteError> {
    let heir = crate::platform::Heir::of(base_dir);
    let dir = crate::temp_copy::folder(crate::temp_copy::WIKI, base_dir)
        .map_err(|e| WikiWriteError::Other(crate::dialog::clean(&e.to_string())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700))
            .map_err(|e| WikiWriteError::Permission(crate::dialog::clean(&e.to_string())))?;
    }
    crate::temp_copy::close_old_once(&dir);
    let (dir_path, held) = Held::new(dir);
    #[cfg(unix)]
    give_dir_to_heir(&dir_path, &heir);
    let safe_slug: String = slug
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(40)
        .collect();
    let file_name = if safe_slug.is_empty() {
        "wiki.md".to_string()
    } else {
        format!("{safe_slug}.md")
    };
    let file_path = dir_path.join(file_name);
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&file_path)
        .map_err(|e| WikiWriteError::Other(crate::dialog::clean(&e.to_string())))?;
    heir.give(&f);
    f.write_all(bytes)
        .map_err(|e| WikiWriteError::Other(crate::dialog::clean(&e.to_string())))?;
    Ok((dir_path, file_path, held))
}

#[cfg(unix)]
fn give_dir_to_heir(dir: &Path, heir: &crate::platform::Heir) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(opened) = fs::File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(dir)
    {
        heir.give(&opened);
    }
}

/// Pure ownership-inheritance rule for local wiki directories, pages, and
/// drafts: when `euid == 0` inside a folder owned by a non-root user, hand
/// created items to `(folder_uid, folder_gid)`.
#[cfg(all(unix, test))]
pub(crate) fn wiki_heir_for(euid: u32, folder_uid: u32, folder_gid: u32) -> Option<(u32, u32)> {
    (euid == 0 && folder_uid != 0).then_some((folder_uid, folder_gid))
}

/// Ownership rule for local wiki page writes when run as root:
/// - existing page: preserve its own `(uid, gid)` (even if different from folder)
/// - new page: inherit non-root folder's `(uid, gid)`
#[cfg(unix)]
pub(crate) fn local_page_owner_for(
    euid: u32,
    existing: Option<(u32, u32)>,
    folder: (u32, u32),
) -> Option<(u32, u32)> {
    if euid != 0 {
        return None;
    }
    match existing {
        Some(owner) => Some(owner),
        None => (folder.0 != 0).then_some(folder),
    }
}

/// True when running as root and `path` is owned by root (e.g. a draft in
/// `/tmp`), so messages can tell the user it is root's `0600` file.
pub(crate) fn is_root_owned_draft(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        euid == 0 && fs::symlink_metadata(path).is_ok_and(|m| m.uid() == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// True when `part` is a reserved Windows device name (with or without an
/// extension), including `CONIN$`, `CONOUT$`, and `COM`/`LPT` with ASCII or
/// superscript digits (`¹`, `²`, `³`).
fn is_windows_device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    let numbered = |p: &str| {
        stem.strip_prefix(p).is_some_and(|n| {
            matches!(n.as_bytes(), [b'1'..=b'9'])
                || matches!(n, "\u{00b9}" | "\u{00b2}" | "\u{00b3}")
        })
    };
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || numbered("COM")
        || numbered("LPT")
}

/// Validate and split a relative wiki file path (`index.md` or
/// `pages/a/b.md`) into `(dir_segments, file_name)`. When `windows` is true,
/// also refuses `:`, reserved device names (`CON`, `NUL`, `COM1`..`LPT9`,
/// including with extensions), and trailing `.` or space.
fn split_rel_file_for(
    rel_file: &Path,
    windows: bool,
) -> Result<(Vec<String>, String), WikiWriteError> {
    let mut parts = Vec::new();
    for comp in rel_file.components() {
        let std::path::Component::Normal(os) = comp else {
            return Err(WikiWriteError::Unsafe(
                t("잘못된 위키 경로", "Invalid wiki path").to_string(),
            ));
        };
        let Some(s) = os.to_str() else {
            return Err(WikiWriteError::Unsafe(
                t("잘못된 위키 경로", "Invalid wiki path").to_string(),
            ));
        };
        if s.is_empty()
            || s == "."
            || s == ".."
            || s.contains('/')
            || s.contains('\\')
            || s.chars().any(char::is_control)
        {
            return Err(WikiWriteError::Unsafe(
                t("잘못된 위키 경로", "Invalid wiki path").to_string(),
            ));
        }
        if windows
            && (s.contains(':')
                || s.ends_with('.')
                || s.ends_with(' ')
                || is_windows_device_name(s))
        {
            return Err(WikiWriteError::Unsafe(
                t("잘못된 위키 경로", "Invalid wiki path").to_string(),
            ));
        }
        parts.push(s.to_string());
    }
    let Some(base) = parts.pop() else {
        return Err(WikiWriteError::Unsafe(
            t("잘못된 위키 경로", "Invalid wiki path").to_string(),
        ));
    };
    if !base.ends_with(".md") {
        return Err(WikiWriteError::Unsafe(
            t("잘못된 위키 경로", "Invalid wiki path").to_string(),
        ));
    }
    Ok((parts, base))
}

fn stat_ino_no_follow(os: &RemoteOs) -> &'static str {
    match os {
        RemoteOs::Bsd => "stat -f %i --",
        RemoteOs::Linux | RemoteOs::Other(_) => "stat -c %i --",
    }
}

fn stat_meta_no_follow(os: &RemoteOs) -> &'static str {
    match os {
        RemoteOs::Bsd => "stat -f '%Mp%Lp %u %g' --",
        RemoteOs::Linux | RemoteOs::Other(_) => "stat -c '%a %u %g' --",
    }
}

fn stat_size_no_follow(os: &RemoteOs) -> &'static str {
    match os {
        RemoteOs::Bsd => "stat -f %z --",
        RemoteOs::Linux | RemoteOs::Other(_) => "stat -c %s --",
    }
}

/// `stat` stamp without `-L` (never follows symlinks):
/// `inode mtime ctime size mode uid gid`.
fn stat_stamp_no_follow(os: &RemoteOs, target_expr: &str) -> String {
    let (flag, fine, coarse) = match os {
        RemoteOs::Bsd => (
            "-f",
            "%i %Fm %Fc %z %Mp%Lp %u %g",
            "%i %m %c %z %Mp%Lp %u %g",
        ),
        RemoteOs::Linux | RemoteOs::Other(_) => {
            ("-c", "%i %.9Y %.9Z %s %a %u %g", "%i %Y %Z %s %a %u %g")
        }
    };
    format!(
        "stat {flag} '{fine}' -- {target_expr} 2>/dev/null || stat {flag} '{coarse}' -- {target_expr}"
    )
}

/// Check whether `target_expr` carries an ACL beyond POSIX mode bits (`+`).
fn acl_check_snippet(os: &RemoteOs, target_expr: &str, exit_code: i32) -> String {
    match os {
        RemoteOs::Bsd => format!(
            "if a=$(ls -lde -- {target_expr} 2>/dev/null); then \
             l=$(printf '%s\\n' \"$a\" | sed 1d) || exit 1; \
             [ -z \"$l\" ] || exit {exit_code}; \
             else a=$(ls -ld -- {target_expr}) || exit 1; \
             case $a in ??????????+*) exit {exit_code};; esac; fi"
        ),
        RemoteOs::Linux | RemoteOs::Other(_) => format!(
            "a=$(ls -ld -- {target_expr}) || exit 1; \
             case $a in ??????????+*) exit {exit_code};; esac"
        ),
    }
}

/// Strict OpenSSH-style check for every ancestor ABOVE `root` (from `root`'s
/// parent up to `/`) so users outside the wiki group cannot swap `wiki_dir`.
fn parent_dirs_check_snippet(os: &RemoteOs) -> String {
    let meta = stat_meta_no_follow(os);
    // Match `remote::safe_dirs_check`: on macOS/BSD, only `allow` ACLs that
    // grant writes count on ancestor dirs (so `/Users`'s `deny delete` passes).
    let acl = match os {
        RemoteOs::Bsd => format!(
            "if a=$(ls -lde -- \"$p_dir\" 2>/dev/null); then \
             l=$(printf '%s\\n' \"$a\" | sed 1d) || exit 1; \
             m=$(printf '%s\\n' \"$l\" | grep -E ' allow .*(add_file|add_subdirectory|delete_child|write)'); \
             [ $? -le 1 ] || exit 1; [ -z \"$m\" ] || exit {EXIT_UNSAFE_PARENT}; \
             else a=$(ls -ld -- \"$p_dir\") || exit 1; \
             case $a in ??????????+*) exit {EXIT_UNSAFE_PARENT};; esac; fi"
        ),
        RemoteOs::Linux | RemoteOs::Other(_) => format!(
            "a=$(ls -ld -- \"$p_dir\") || exit 1; \
             case $a in ??????????+*) exit {EXIT_UNSAFE_PARENT};; esac"
        ),
    };
    format!(
        "chk_parent() {{ \
         p_dir=\"$1\"; \
         pm=$({meta} \"$p_dir\") || exit {EXIT_UNSAFE_PARENT}; set -- $pm; \
         p_mode=$1; p_uid=$2; p_gid=$3; \
         [ \"$p_uid\" = 0 ] || [ \"$p_uid\" = \"$me\" ] || exit {EXIT_UNSAFE_PARENT}; \
         {acl}; \
         [ $(( 0$p_mode & 512 )) -ne 0 ] && return 0; \
         [ $(( 0$p_mode & 2 )) -eq 0 ] || exit {EXIT_UNSAFE_PARENT}; \
         [ $(( 0$p_mode & 16 )) -eq 0 ] && return 0; \
         u=$(id -un) && [ -n \"$u\" ] && [ \"$p_gid\" = \"$(id -g)\" ] && [ \"$(id -gn)\" = \"$u\" ] || exit {EXIT_UNSAFE_PARENT}; \
         e=$(getent group \"$p_gid\" 2>/dev/null) || exit {EXIT_UNSAFE_PARENT}; \
         case $e in *:) ;; *) exit {EXIT_UNSAFE_PARENT};; esac; \
         pw=$(getent passwd 2>/dev/null) && [ -n \"$pw\" ] || exit {EXIT_UNSAFE_PARENT}; \
         other=$(printf '%s\\n' \"$pw\" | awk -F: -v g=\"$p_gid\" -v u=\"$u\" '$4 == g && $1 != u') || exit {EXIT_UNSAFE_PARENT}; \
         [ -z \"$other\" ] || exit {EXIT_UNSAFE_PARENT}; }}; \
         if [ \"$root\" != / ]; then \
         pc=${{root%/*}}; [ -n \"$pc\" ] || pc=/; \
         while :; do chk_parent \"$pc\"; [ \"$pc\" = / ] && break; pc=${{pc%/*}}; [ -n \"$pc\" ] || pc=/; done; \
         fi"
    )
}

/// Shared wiki directory trust check for `wiki_dir` itself and subdirs below
/// it (called as `chk_wiki_dir .`): refuses `o+w` (even sticky `1777`), and
/// allows owner (`me` or `0`) or `g+w` when user belongs to the dir's group.
fn wiki_dir_check_snippet(os: &RemoteOs) -> String {
    let meta = stat_meta_no_follow(os);
    format!(
        "chk_wiki_dir() {{ \
         wm=$({meta} \"$1\") || exit {EXIT_DENIED}; set -- $wm; \
         wd_mode=$1; wd_uid=$2; wd_gid=$3; \
         [ $(( 0$wd_mode & 2 )) -eq 0 ] || exit {EXIT_WORLD_WRITABLE}; \
         if [ \"$me\" = 0 ] || [ \"$wd_uid\" = \"$me\" ]; then return 0; fi; \
         [ $(( 0$wd_mode & 16 )) -ne 0 ] || exit {EXIT_DIR_NOT_ALLOWED}; \
         case \" $my_groups \" in *\" $wd_gid \"*) return 0;; *) exit {EXIT_DIR_NOT_ALLOWED};; esac; }}"
    )
}

/// Build the POSIX `sh` script (as raw bytes, preserving non-UTF-8 paths) that
/// reads a remote wiki page for editing, returning `<stamp>\0<raw-bytes>` on
/// stdout. Never follows symlinks below `wiki_dir`, refuses files >
/// `MAX_WIKI_BYTES` or with ACLs (`+`), and re-verifies the stamp AFTER `cat`.
pub fn remote_wiki_read_for_edit_cmd(
    os: &RemoteOs,
    wiki_dir: &[u8],
    rel_file: &Path,
) -> Result<Vec<u8>, WikiWriteError> {
    let (dir_segs, base) = split_rel_file_for(rel_file, false)?;
    let quoted_dir = quote_remote_wiki_dir(wiki_dir);
    let q_base = sh_quote(base.as_bytes());
    let size_cmd = stat_size_no_follow(os);
    let stamp_cmd = stat_stamp_no_follow(os, "\"./$base\"");
    let acl_cmd = acl_check_snippet(os, "\"./$base\"", EXIT_HAS_ACL);

    let mut script = Vec::with_capacity(quoted_dir.len() + 720);
    script.extend_from_slice(
        b"unset CDPATH; LC_ALL=C; tmo=''; if timeout 1 true 2>/dev/null; then tmo='timeout 10'; fi; d=",
    );
    script.extend_from_slice(&quoted_dir);
    script.extend_from_slice(
        format!(
            "; if [ ! -e \"$d\" ] && [ ! -L \"$d\" ]; then exit {EXIT_WIKI_DIR_MISSING}; fi\
             ; if [ ! -d \"$d\" ]; then exit {EXIT_NOT_DIR}; fi\
             ; cd -P -- \"$d\" || exit {EXIT_DENIED}\
             ; root=$(pwd -P) || exit 1\
             ; expect_dir=\"$root\""
        )
        .as_bytes(),
    );
    for seg in &dir_segs {
        let q_seg = sh_quote(seg.as_bytes());
        script.extend_from_slice(b"; seg=");
        script.extend_from_slice(&q_seg);
        script.extend_from_slice(
            format!(
                "; if [ -L \"./$seg\" ]; then exit {EXIT_SYMLINK}; fi\
                 ; if [ ! -e \"./$seg\" ]; then exit {EXIT_FILE_MISSING}; fi\
                 ; if [ ! -d \"./$seg\" ]; then exit {EXIT_NOT_DIR}; fi\
                 ; cd -P -- \"./$seg\" || exit {EXIT_DENIED}\
                 ; if [ \"$expect_dir\" = / ]; then expect_dir=\"/$seg\"; else expect_dir=\"$expect_dir/$seg\"; fi\
                 ; [ \"$(pwd -P)\" = \"$expect_dir\" ] || exit {EXIT_SYMLINK}"
            )
            .as_bytes(),
        );
    }
    script.extend_from_slice(b"; base=");
    script.extend_from_slice(&q_base);
    script.extend_from_slice(
        format!(
            "; if [ -L \"./$base\" ]; then exit {EXIT_SYMLINK}; fi\
             ; if [ ! -e \"./$base\" ]; then exit {EXIT_FILE_MISSING}; fi\
             ; if [ ! -f \"./$base\" ]; then exit {EXIT_NOT_REGULAR}; fi\
             ; sz=$({size_cmd} \"./$base\") || exit {EXIT_DENIED}\
             ; [ \"$sz\" -le {MAX_WIKI_BYTES} ] || exit {EXIT_TOO_LARGE}\
             ; {acl_cmd}\
             ; s=$({stamp_cmd}) || exit {EXIT_DENIED}\
             ; if [ -L \"./$base\" ] || [ ! -f \"./$base\" ]; then exit {EXIT_CHANGED}; fi\
             ; raw_k=$($tmo cksum -- \"./$base\") || exit {EXIT_DENIED}; set -- $raw_k; k=\"$1 $2\"\
             ; [ \"$({stamp_cmd})\" = \"$s\" ] || exit {EXIT_CHANGED}\
             ; printf '%s %s\\0' \"$s\" \"$k\"\
             ; $tmo cat -- \"./$base\" || exit {EXIT_DENIED}\
             ; [ \"$({stamp_cmd})\" = \"$s\" ] || exit {EXIT_CHANGED}"
        )
        .as_bytes(),
    );
    Ok(script)
}

/// Parse stdout/stderr/exit code of [`remote_wiki_read_for_edit_cmd`].
pub fn parse_remote_read_for_edit(
    code: Option<i32>,
    stdout: &[u8],
    stderr: &[u8],
    wiki_dir: &Path,
) -> Result<WikiEditPayload, WikiWriteError> {
    match code {
        Some(0) => {
            let Some(nul) = stdout.iter().position(|&b| b == 0) else {
                return Err(WikiWriteError::Other(
                    t(
                        "원격 위키 응답 형식이 잘못됨",
                        "Malformed remote wiki response",
                    )
                    .to_string(),
                ));
            };
            let stamp = stdout[..nul].to_vec();
            let bytes = stdout[nul + 1..].to_vec();
            validate_wiki_write_bytes(&bytes)?;
            Ok(WikiEditPayload {
                bytes,
                stamp: WikiStamp::Existing(stamp),
            })
        }
        Some(EXIT_WIKI_DIR_MISSING) => Err(WikiWriteError::MissingWikiDir(crate::tr!(
            "위키 폴더가 없습니다. 생성 명령: {}",
            "Wiki folder does not exist. Create it with: {}",
            admin_mkdir_hint(wiki_dir)
        ))),
        Some(EXIT_FILE_MISSING) => Err(WikiWriteError::MissingPage(
            t("위키 문서가 없습니다.", "Wiki page does not exist.").to_string(),
        )),
        Some(EXIT_SYMLINK) => Err(WikiWriteError::Unsafe(
            t(
                "위키 안의 심볼릭 링크는 편집할 수 없습니다.",
                "Symlinks inside wiki cannot be edited.",
            )
            .to_string(),
        )),
        Some(EXIT_NOT_REGULAR) | Some(EXIT_NOT_DIR) => Err(WikiWriteError::Unsafe(
            t("일반 파일이 아닙니다.", "Not a regular file.").to_string(),
        )),
        Some(EXIT_TOO_LARGE) => Err(WikiWriteError::TooLarge(
            t(
                "256 KiB를 넘는 위키 문서는 편집할 수 없습니다.",
                "Wiki pages larger than 256 KiB cannot be edited.",
            )
            .to_string(),
        )),
        Some(EXIT_HAS_ACL) => Err(WikiWriteError::HasAcl(
            t(
                "확장 권한(ACL)이 설정된 문서는 덮어쓸 수 없습니다.",
                "Cannot edit a page that has an extended ACL.",
            )
            .to_string(),
        )),
        Some(EXIT_CHANGED) => Err(WikiWriteError::Conflict(
            t(
                "읽는 도중 문서가 바뀌었습니다. 다시 시도하세요.",
                "Page changed while reading. Please try again.",
            )
            .to_string(),
        )),
        Some(EXIT_DENIED) => Err(WikiWriteError::Permission(first_stderr_line(
            stderr,
            t(
                "위키 문서를 읽을 권한이 없습니다.",
                "Permission denied reading wiki page.",
            ),
        ))),
        c => Err(WikiWriteError::Other(first_stderr_line(
            stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
        ))),
    }
}

/// Build the POSIX `sh` script (as raw bytes) that writes `size` bytes from
/// `stdin` into `<wiki_dir>/<rel_file>` using a private `0700` staging
/// directory (`mktemp -d`), `cd -P` + `pwd -P`, umask-only `mkdir`, and
/// post-move inode verification.
pub fn remote_wiki_write_cmd(
    os: &RemoteOs,
    wiki_dir: &[u8],
    rel_file: &Path,
    size: usize,
    expect: &WikiStamp,
) -> Result<Vec<u8>, WikiWriteError> {
    let (dir_segs, base) = split_rel_file_for(rel_file, false)?;
    let quoted_dir = quote_remote_wiki_dir(wiki_dir);
    let q_base = sh_quote(base.as_bytes());
    let meta_cmd = stat_meta_no_follow(os);
    let ino_cmd = stat_ino_no_follow(os);
    let stamp_cmd = stat_stamp_no_follow(os, "\"../$base\"");
    let acl_cmd = acl_check_snippet(os, "\"../$base\"", EXIT_HAS_ACL);
    let parent_chk = parent_dirs_check_snippet(os);
    let wiki_chk = wiki_dir_check_snippet(os);

    let mut script = Vec::with_capacity(quoted_dir.len() + 2600);
    script.extend_from_slice(
        b"unset CDPATH; LC_ALL=C; me=$(id -u) && [ -n \"$me\" ] || exit 1; my_groups=$(id -G) || exit 1; tmo=''; if timeout 1 true 2>/dev/null; then tmo='timeout 10'; fi; d=",
    );
    script.extend_from_slice(&quoted_dir);
    script.extend_from_slice(
        format!(
            "; if [ ! -e \"$d\" ] && [ ! -L \"$d\" ]; then exit {EXIT_WIKI_DIR_MISSING}; fi\
             ; if [ ! -d \"$d\" ]; then exit {EXIT_NOT_DIR}; fi\
             ; cd -P -- \"$d\" || exit {EXIT_DENIED}\
             ; root=$(pwd -P) || exit 1\
             ; {parent_chk}\
             ; {wiki_chk}\
             ; chk_wiki_dir .\
             ; if [ $(( 0$wd_mode & 16 )) -ne 0 ]; then \
                 if [ $(( 0$wd_mode & 4 )) -ne 0 ]; then dir_umask=002; new_file_mode=0664; \
                 else dir_umask=007; new_file_mode=0660; fi; \
               else dir_umask=077; new_file_mode=0600; fi\
             ; expect_dir=\"$root\""
        )
        .as_bytes(),
    );
    // New subfolders: plain `mkdir` under the right umask and NOTHING by name
    // after it; verify `pwd -P` right after EVERY `cd -P` inside the loop so a
    // swapped parent can never redirect a subsequent `mkdir` outside wiki_dir.
    for seg in &dir_segs {
        let q_seg = sh_quote(seg.as_bytes());
        script.extend_from_slice(b"; seg=");
        script.extend_from_slice(&q_seg);
        script.extend_from_slice(
            format!(
                "; if [ -L \"./$seg\" ]; then exit {EXIT_SYMLINK}; fi\
                 ; if [ ! -e \"./$seg\" ]; then (umask \"$dir_umask\" && mkdir -- \"./$seg\") || exit {EXIT_DENIED}; fi\
                 ; if [ -L \"./$seg\" ]; then exit {EXIT_SYMLINK}; fi\
                 ; if [ ! -d \"./$seg\" ]; then exit {EXIT_NOT_DIR}; fi\
                 ; cd -P -- \"./$seg\" || exit {EXIT_DENIED}\
                 ; if [ \"$expect_dir\" = / ]; then expect_dir=\"/$seg\"; else expect_dir=\"$expect_dir/$seg\"; fi\
                 ; [ \"$(pwd -P)\" = \"$expect_dir\" ] || exit {EXIT_SYMLINK}\
                 ; chk_wiki_dir ."
            )
            .as_bytes(),
        );
    }
    script.extend_from_slice(b"; base=");
    script.extend_from_slice(&q_base);
    // Create private 0700 staging directory, pin it as cwd, verify pwd -P,
    // uid == me, and mode & 0777 == 0700. Probe `mv -fT` (GNU) vs `mv -fh`
    // (BSD/macOS) inside the private dir so we never follow a swapped
    // symlink-to-directory on replace.
    script.extend_from_slice(
        format!(
            "; if [ -L \"./$base\" ]; then exit {EXIT_SYMLINK}; fi\
             ; if [ -d \"./$base\" ]; then exit {EXIT_IS_DIR}; fi\
             ; st_dir=''\
             ; cleanup() {{ if [ -n \"$st_dir\" ]; then rm -f -- ./t ./.pl ./.pf 2>/dev/null; rmdir -- ./.pd 2>/dev/null; cd .. 2>/dev/null && rmdir -- \"./$st_dir\" 2>/dev/null; st_dir=''; fi; }}\
             ; trap 'cleanup' EXIT\
             ; trap 'cleanup; exit 143' HUP INT TERM\
             ; s=$(umask 077 && mktemp -d ./.hdir-wiki.XXXXXX) || exit {EXIT_DENIED}\
             ; st_name=${{s#./}}\
             ; if [ -L \"./$st_name\" ]; then exit {EXIT_SYMLINK}; fi\
             ; cd -P -- \"./$st_name\" || exit {EXIT_DENIED}\
             ; if [ \"$expect_dir\" = / ]; then expect_stage=\"/$st_name\"; else expect_stage=\"$expect_dir/$st_name\"; fi\
             ; [ \"$(pwd -P)\" = \"$expect_stage\" ] || exit {EXIT_SYMLINK}\
             ; sm=$({meta_cmd} .) || exit {EXIT_DENIED}; set -- $sm\
             ; [ \"$2\" = \"$me\" ] && [ $(( 0$1 & 511 )) -eq 448 ] || exit {EXIT_DIR_NOT_ALLOWED}\
             ; st_dir=\"$st_name\"\
             ; mv_flag=''; mv_nflag=''\
             ; if mkdir ./.pd && ln -s ./.pd ./.pl && : > ./.pf; then \
                 if mv -fT ./.pf ./.pl 2>/dev/null && [ -f ./.pl ] && [ ! -L ./.pl ]; then mv_flag='-fT'; mv_nflag='-nT'; \
                 else \
                   rm -f -- ./.pl ./.pf; \
                   if ln -s ./.pd ./.pl && : > ./.pf && mv -fh ./.pf ./.pl 2>/dev/null && [ -f ./.pl ] && [ ! -L ./.pl ]; then mv_flag='-fh'; mv_nflag='-nh'; fi; \
                 fi; \
               fi\
             ; rm -f -- ./.pl ./.pf; rmdir -- ./.pd 2>/dev/null\
             ; (umask 077 && cat > ./t) || exit 1\
             ; [ \"$(wc -c < ./t | tr -d ' ')\" = {size} ] || exit {EXIT_SIZE}"
        )
        .as_bytes(),
    );

    match expect {
        WikiStamp::MustNotExist => {
            script.extend_from_slice(
                format!(
                    "; if [ -L \"../$base\" ]; then exit {EXIT_SYMLINK}; fi\
                     ; if [ -d \"../$base\" ]; then exit {EXIT_IS_DIR}; fi\
                     ; if [ -e \"../$base\" ]; then exit {EXIT_EXISTS}; fi\
                     ; tm=$({meta_cmd} ./t) || exit 1; set -- $tm; t_gid=$3\
                     ; if [ \"$t_gid\" != \"$wd_gid\" ] && {{ [ \"$me\" = 0 ] || [ $(( 0$wd_mode & 16 )) -ne 0 ]; }}; then \
                         chgrp \"$wd_gid\" ./t || exit {EXIT_GROUP}; \
                       fi\
                     ; chmod \"$new_file_mode\" ./t || exit 1\
                     ; t_ino=$({ino_cmd} ./t) || exit 1\
                     ; if [ -L \"../$base\" ]; then exit {EXIT_SYMLINK}; fi\
                     ; if [ -d \"../$base\" ]; then exit {EXIT_IS_DIR}; fi\
                     ; if ln -n -- ./t \"../$base\" 2>/dev/null; then \
                         if [ -L \"../$base\" ] || [ ! -f \"../$base\" ]; then exit 1; fi; \
                         if [ \"$({ino_cmd} \"../$base\")\" != \"$t_ino\" ]; then cleanup; trap - EXIT HUP INT TERM; exit {EXIT_CHANGED_AFTER_SAVE}; fi; \
                         cleanup; trap - EXIT HUP INT TERM; exit 0; \
                       fi\
                     ; if [ -e \"../$base\" ] || [ -L \"../$base\" ]; then exit {EXIT_EXISTS}; fi\
                     ; if [ -z \"$mv_nflag\" ] && [ \"$me\" = 0 ] && [ $(( 0$wd_mode & 18 )) -ne 0 ]; then exit {EXIT_NO_SAFE_MV}; fi\
                     ; mv ${{mv_nflag:--n}} -- ./t \"../$base\" && [ ! -e ./t ] || exit {EXIT_EXISTS}\
                     ; if [ -L \"../$base\" ] || [ ! -f \"../$base\" ]; then exit 1; fi\
                     ; if [ \"$({ino_cmd} \"../$base\")\" != \"$t_ino\" ]; then cleanup; trap - EXIT HUP INT TERM; exit {EXIT_CHANGED_AFTER_SAVE}; fi\
                     ; cleanup; trap - EXIT HUP INT TERM; exit 0"
                )
                .as_bytes(),
            );
        }
        WikiStamp::Existing(stamp) => {
            let q_expect = sh_quote(stamp);
            script.extend_from_slice(
                format!(
                    "; if [ -z \"$mv_flag\" ] && [ \"$me\" = 0 ] && [ $(( 0$wd_mode & 18 )) -ne 0 ]; then exit {EXIT_NO_SAFE_MV}; fi\
                     ; if [ -L \"../$base\" ]; then exit {EXIT_SYMLINK}; fi\
                     ; if [ ! -e \"../$base\" ]; then exit {EXIT_CHANGED}; fi\
                     ; if [ ! -f \"../$base\" ]; then exit {EXIT_NOT_REGULAR}; fi\
                     ; {acl_cmd}\
                     ; om=$({meta_cmd} \"../$base\") || exit {EXIT_CHANGED}; set -- $om; orig_mode=$1; orig_uid=$2; orig_gid=$3\
                     ; if [ \"$me\" != 0 ] && [ $(( 0$wd_mode & 512 )) -ne 0 ] && [ \"$orig_uid\" != \"$me\" ]; then exit {EXIT_STICKY_OTHER_OWNER}; fi\
                     ; if [ \"$me\" = 0 ]; then \
                         chown \"$orig_uid:$orig_gid\" ./t || exit 1; \
                       else \
                         tm=$({meta_cmd} ./t) || exit 1; set -- $tm; t_gid=$3; \
                         if [ \"$t_gid\" != \"$orig_gid\" ]; then chgrp \"$orig_gid\" ./t || exit {EXIT_GROUP}; fi; \
                       fi\
                     ; clean_mode=$(printf '%04o' $(( 0$orig_mode & 438 )))\
                     ; chmod \"$clean_mode\" ./t || exit 1\
                     ; t_ino=$({ino_cmd} ./t) || exit 1\
                     ; if [ -L \"../$base\" ]; then exit {EXIT_SYMLINK}; fi\
                     ; if [ ! -f \"../$base\" ]; then exit {EXIT_CHANGED}; fi\
                     ; s=$({stamp_cmd}) || exit {EXIT_CHANGED}\
                     ; if [ -L \"../$base\" ] || [ ! -f \"../$base\" ]; then exit {EXIT_CHANGED}; fi\
                     ; raw_k=$($tmo cksum -- \"../$base\") || exit {EXIT_CHANGED}; set -- $raw_k; k=\"$1 $2\"\
                     ; [ \"$({stamp_cmd})\" = \"$s\" ] || exit {EXIT_CHANGED}\
                     ; [ \"$s $k\" = "
                )
                .as_bytes(),
            );
            script.extend_from_slice(&q_expect);
            script.extend_from_slice(
                format!(
                    " ] || exit {EXIT_CHANGED}\
                     ; if [ -L \"../$base\" ]; then exit {EXIT_SYMLINK}; fi\
                     ; if [ -d \"../$base\" ]; then exit {EXIT_IS_DIR}; fi\
                     ; mv ${{mv_flag:--f}} -- ./t \"../$base\" || exit 1\
                     ; if [ -L \"../$base\" ] || [ ! -f \"../$base\" ]; then exit 1; fi\
                     ; if [ \"$({ino_cmd} \"../$base\")\" != \"$t_ino\" ]; then cleanup; trap - EXIT HUP INT TERM; exit {EXIT_CHANGED_AFTER_SAVE}; fi\
                     ; cleanup; trap - EXIT HUP INT TERM"
                )
                .as_bytes(),
            );
        }
    }
    Ok(script)
}

/// Parse the exit code and stderr of [`remote_wiki_write_cmd`].
pub fn parse_remote_write(
    code: Option<i32>,
    stderr: &[u8],
    wiki_dir: &Path,
) -> Result<(), WikiWriteError> {
    match code {
        Some(0) => Ok(()),
        Some(EXIT_WIKI_DIR_MISSING) => Err(WikiWriteError::MissingWikiDir(crate::tr!(
            "위키 폴더가 없습니다. 생성 명령: {}",
            "Wiki folder does not exist. Create it with: {}",
            admin_mkdir_hint(wiki_dir)
        ))),
        Some(EXIT_WORLD_WRITABLE) => Err(WikiWriteError::Unsafe(
            t(
                "남에게 쓰기가 열린 폴더(o+w)에는 위키를 저장하지 않습니다.",
                "Refused to write wiki in a world-writable (o+w) directory.",
            )
            .to_string(),
        )),
        Some(EXIT_UNSAFE_PARENT) => Err(WikiWriteError::Unsafe(
            t(
                "위키 상위 경로의 권한이 안전하지 않아 저장하지 않습니다.",
                "Refused to write: an ancestor directory above wiki_dir is unsafe.",
            )
            .to_string(),
        )),
        Some(EXIT_DIR_NOT_ALLOWED) => Err(WikiWriteError::Permission(
            t(
                "이 위키 폴더에 쓸 권한이 없습니다(소유자 또는 그룹 쓰기 권한 필요).",
                "No write permission on this wiki folder (must own it or belong to its writable group).",
            )
            .to_string(),
        )),
        Some(EXIT_SYMLINK) => Err(WikiWriteError::Unsafe(
            t(
                "위키 안의 심볼릭 링크에는 저장하지 않습니다.",
                "Refused to write through a symlink inside wiki_dir.",
            )
            .to_string(),
        )),
        Some(EXIT_IS_DIR) => Err(WikiWriteError::Unsafe(
            t(
                "같은 이름의 폴더가 있어 저장할 수 없습니다.",
                "Cannot save: a directory exists at the target path.",
            )
            .to_string(),
        )),
        Some(EXIT_NOT_REGULAR) | Some(EXIT_NOT_DIR) => Err(WikiWriteError::Unsafe(
            t("일반 파일이 아닙니다.", "Target is not a regular file.").to_string(),
        )),
        Some(EXIT_HAS_ACL) => Err(WikiWriteError::HasAcl(
            t(
                "확장 권한(ACL)이 설정된 문서는 덮어쓰지 않습니다.",
                "Not saved: the existing page has an extended ACL.",
            )
            .to_string(),
        )),
        Some(EXIT_STICKY_OTHER_OWNER) => Err(WikiWriteError::StickyOtherOwner(
            t(
                "스티키 디렉터리에서는 다른 소유자의 문서를 교체할 수 없습니다(공용 위키는 2775 권장).",
                "Cannot replace another owner's page in a sticky directory (2775 is recommended for shared wikis).",
            )
            .to_string(),
        )),
        Some(EXIT_GROUP) => Err(WikiWriteError::Permission(
            t(
                "원본 문서의 그룹을 유지할 수 없어 저장하지 않습니다.",
                "Not saved: could not preserve the wiki page's group.",
            )
            .to_string(),
        )),
        Some(EXIT_CHANGED) => Err(WikiWriteError::Conflict(
            t(
                "편집하는 동안 다른 사람이 이 문서를 수정했습니다.",
                "Someone else changed this page while you were editing.",
            )
            .to_string(),
        )),
        Some(EXIT_EXISTS) => Err(WikiWriteError::Conflict(
            t(
                "같은 폴더의 위키 문서가 이미 생성되었습니다.",
                "A wiki page for this folder was already created.",
            )
            .to_string(),
        )),
        Some(EXIT_SIZE) => Err(WikiWriteError::Other(
            t("저장된 파일 크기가 맞지 않습니다.", "Written file size does not match.").to_string(),
        )),
        Some(EXIT_NO_SAFE_MV) => Err(WikiWriteError::Unsafe(
            t(
                "이 서버의 mv가 링크 비추적(-T/-h)을 지원하지 않아 root 권한으로 공유 폴더의 문서를 교체하지 않습니다.",
                "Refused: this server's mv lacks -T/-h, so root will not replace a page in a shared writable folder.",
            )
            .to_string(),
        )),
        Some(EXIT_CHANGED_AFTER_SAVE) => Err(WikiWriteError::Conflict(
            t(
                "저장되었지만 직후 다른 사람이 문서를 수정했습니다.",
                "Saved, but someone else changed the page right after.",
            )
            .to_string(),
        )),
        Some(EXIT_DENIED) => Err(WikiWriteError::Permission(first_stderr_line(
            stderr,
            t("위키 폴더에 쓸 권한이 없습니다.", "Permission denied writing wiki page."),
        ))),
        c => Err(WikiWriteError::Other(first_stderr_line(
            stderr,
            &crate::tr!("종료 코드 {}", "exit code {}", c.unwrap_or(-1)),
        ))),
    }
}

/// Build the POSIX `sh` script (as raw bytes) that deletes
/// `<wiki_dir>/<rel_file>` after verifying `cd -P` + `pwd -P`, directory trust,
/// sticky-other-owner, and the optimistic concurrency stamp. Never cleans up
/// empty parent directories.
pub fn remote_wiki_delete_cmd(
    os: &RemoteOs,
    wiki_dir: &[u8],
    rel_file: &Path,
    expect: &[u8],
) -> Result<Vec<u8>, WikiWriteError> {
    let (dir_segs, base) = split_rel_file_for(rel_file, false)?;
    let quoted_dir = quote_remote_wiki_dir(wiki_dir);
    let q_base = sh_quote(base.as_bytes());
    let q_expect = sh_quote(expect);
    let meta_cmd = stat_meta_no_follow(os);
    let stamp_cmd = stat_stamp_no_follow(os, "\"./$base\"");
    let parent_chk = parent_dirs_check_snippet(os);
    let wiki_chk = wiki_dir_check_snippet(os);

    let mut script = Vec::with_capacity(quoted_dir.len() + 1100);
    script.extend_from_slice(
        b"unset CDPATH; LC_ALL=C; me=$(id -u) && [ -n \"$me\" ] || exit 1; my_groups=$(id -G) || exit 1; tmo=''; if timeout 1 true 2>/dev/null; then tmo='timeout 10'; fi; d=",
    );
    script.extend_from_slice(&quoted_dir);
    script.extend_from_slice(
        format!(
            "; if [ ! -e \"$d\" ] && [ ! -L \"$d\" ]; then exit {EXIT_WIKI_DIR_MISSING}; fi\
             ; if [ ! -d \"$d\" ]; then exit {EXIT_NOT_DIR}; fi\
             ; cd -P -- \"$d\" || exit {EXIT_DENIED}\
             ; root=$(pwd -P) || exit 1\
             ; {parent_chk}\
             ; {wiki_chk}\
             ; chk_wiki_dir .\
             ; expect_dir=\"$root\""
        )
        .as_bytes(),
    );
    for seg in &dir_segs {
        let q_seg = sh_quote(seg.as_bytes());
        script.extend_from_slice(b"; seg=");
        script.extend_from_slice(&q_seg);
        script.extend_from_slice(
            format!(
                "; if [ -L \"./$seg\" ]; then exit {EXIT_SYMLINK}; fi\
                 ; if [ ! -e \"./$seg\" ]; then exit {EXIT_FILE_MISSING}; fi\
                 ; if [ ! -d \"./$seg\" ]; then exit {EXIT_NOT_DIR}; fi\
                 ; cd -P -- \"./$seg\" || exit {EXIT_DENIED}\
                 ; if [ \"$expect_dir\" = / ]; then expect_dir=\"/$seg\"; else expect_dir=\"$expect_dir/$seg\"; fi\
                 ; [ \"$(pwd -P)\" = \"$expect_dir\" ] || exit {EXIT_SYMLINK}\
                 ; chk_wiki_dir ."
            )
            .as_bytes(),
        );
    }
    script.extend_from_slice(b"; base=");
    script.extend_from_slice(&q_base);
    script.extend_from_slice(
        format!(
            "; if [ -L \"./$base\" ]; then exit {EXIT_SYMLINK}; fi\
             ; if [ ! -e \"./$base\" ]; then exit {EXIT_FILE_MISSING}; fi\
             ; if [ ! -f \"./$base\" ]; then exit {EXIT_NOT_REGULAR}; fi\
             ; om=$({meta_cmd} \"./$base\") || exit {EXIT_DENIED}; set -- $om; orig_uid=$2\
             ; if [ \"$me\" != 0 ] && [ $(( 0$wd_mode & 512 )) -ne 0 ] && [ \"$orig_uid\" != \"$me\" ]; then exit {EXIT_STICKY_OTHER_OWNER}; fi\
             ; s=$({stamp_cmd}) || exit {EXIT_CHANGED}\
             ; if [ -L \"./$base\" ] || [ ! -f \"./$base\" ]; then exit {EXIT_CHANGED}; fi\
             ; raw_k=$($tmo cksum -- \"./$base\") || exit {EXIT_CHANGED}; set -- $raw_k; k=\"$1 $2\"\
             ; [ \"$({stamp_cmd})\" = \"$s\" ] || exit {EXIT_CHANGED}\
             ; [ \"$s $k\" = "
        )
        .as_bytes(),
    );
    script.extend_from_slice(&q_expect);
    script.extend_from_slice(
        format!(
            " ] || exit {EXIT_CHANGED}\
             ; rm -- \"./$base\""
        )
        .as_bytes(),
    );
    Ok(script)
}

/// Parse the exit code and stderr of [`remote_wiki_delete_cmd`].
pub fn parse_remote_delete(
    code: Option<i32>,
    stderr: &[u8],
    wiki_dir: &Path,
) -> Result<(), WikiWriteError> {
    match code {
        Some(0) => Ok(()),
        Some(EXIT_FILE_MISSING) => Err(WikiWriteError::MissingPage(
            t("이미 삭제된 문서입니다.", "Page was already deleted.").to_string(),
        )),
        Some(EXIT_STICKY_OTHER_OWNER) => Err(WikiWriteError::StickyOtherOwner(
            t(
                "스티키 디렉터리에서는 다른 소유자의 문서를 삭제할 수 없습니다(공용 위키는 2775 권장).",
                "Cannot delete another owner's page in a sticky directory (2775 is recommended for shared wikis).",
            )
            .to_string(),
        )),
        _ => parse_remote_write(code, stderr, wiki_dir),
    }
}

/// Read a remote wiki page for editing over `session`.
pub fn read_remote_for_edit(
    session: &RemoteSession,
    wiki_dir: &Path,
    rel_file: &Path,
    cancel: &AtomicBool,
) -> Result<WikiEditPayload, WikiWriteError> {
    let cmd =
        remote_wiki_read_for_edit_cmd(&session.os, &remote_bytes(wiki_dir.as_os_str()), rel_file)?;
    let out = session
        .exec_cancellable_within_quiet(&cmd, WIKI_REMOTE_TIMEOUT, cancel)
        .map_err(|e| WikiWriteError::Other(crate::dialog::clean(&e.message())))?;
    parse_remote_read_for_edit(out.code, &out.stdout, &out.stderr, wiki_dir)
}

fn map_remote_write_session_err(
    e: crate::session::SessionError,
    is_delete: bool,
) -> WikiWriteError {
    let msg = e.message();
    if msg == crate::session::timeout_msg() {
        return WikiWriteError::Other(
            if is_delete {
                t(
                    "시간 초과: 서버에서 이미 삭제되었을 수 있습니다.",
                    "Timed out: the page may have already been deleted on the server.",
                )
            } else {
                t(
                    "시간 초과: 서버에 이미 저장되었을 수 있습니다.",
                    "Timed out: the page may have already been saved on the server.",
                )
            }
            .to_string(),
        );
    }
    WikiWriteError::Other(crate::dialog::clean(&msg))
}

/// Write a remote wiki page over `session` via SSH `stdin` (no `scp`).
pub fn write_remote(
    session: &RemoteSession,
    wiki_dir: &Path,
    rel_file: &Path,
    bytes: &[u8],
    expect: &WikiStamp,
    cancel: &AtomicBool,
) -> Result<(), WikiWriteError> {
    validate_wiki_write_bytes(bytes)?;
    let cmd = remote_wiki_write_cmd(
        &session.os,
        &remote_bytes(wiki_dir.as_os_str()),
        rel_file,
        bytes.len(),
        expect,
    )?;
    let out = session
        .exec_with_stdin(&cmd, bytes, WIKI_WRITE_TIMEOUT, cancel)
        .map_err(|e| map_remote_write_session_err(e, false))?;
    parse_remote_write(out.code, &out.stderr, wiki_dir)
}

/// Delete a remote wiki page over `session` after verifying its stamp.
pub fn delete_remote(
    session: &RemoteSession,
    wiki_dir: &Path,
    rel_file: &Path,
    expect: &[u8],
    cancel: &AtomicBool,
) -> Result<(), WikiWriteError> {
    let cmd = remote_wiki_delete_cmd(
        &session.os,
        &remote_bytes(wiki_dir.as_os_str()),
        rel_file,
        expect,
    )?;
    let out = session
        .exec_cancellable_within_quiet(&cmd, WIKI_WRITE_TIMEOUT, cancel)
        .map_err(|e| map_remote_write_session_err(e, true))?;
    parse_remote_delete(out.code, &out.stderr, wiki_dir)
}

/// Ensure the default local `<config>/wiki` directory exists with mode `0700`.
pub fn ensure_default_local_wiki_dir(dir: &Path) -> Result<(), WikiWriteError> {
    match fs::symlink_metadata(dir) {
        Ok(m) if m.file_type().is_dir() => Ok(()),
        Ok(_) => Err(WikiWriteError::Unsafe(
            t(
                "위키 경로가 폴더가 아닙니다.",
                "Wiki path is not a directory.",
            )
            .to_string(),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            crate::platform::make_dirs(dir, true)
                .map_err(|e| WikiWriteError::Permission(crate::dialog::clean(&e.to_string())))?;
            Ok(())
        }
        Err(e) => Err(WikiWriteError::Permission(crate::dialog::clean(
            &e.to_string(),
        ))),
    }
}

/// True when `m` is a symlink or (on Windows) a reparse point / junction.
fn is_link_or_reparse(m: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        m.file_type().is_symlink() || (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        m.file_type().is_symlink()
    }
}

fn check_local_dir_not_world_writable(dir: &Path) -> Result<(), WikiWriteError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dir)
            .map_err(|e| WikiWriteError::Permission(crate::dialog::clean(&e.to_string())))?
            .permissions()
            .mode();
        if (mode & 0o002) != 0 {
            return Err(WikiWriteError::Unsafe(
                t(
                    "남에게 쓰기가 열린 폴더(o+w)에는 위키를 저장하지 않습니다.",
                    "Refused to write wiki in a world-writable (o+w) directory.",
                )
                .to_string(),
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Read a local wiki page for editing (raw UTF-8 bytes + `len:sha256` stamp).
pub fn local_wiki_read_for_edit(
    wiki_dir: &Path,
    rel_file: &Path,
) -> Result<WikiEditPayload, WikiWriteError> {
    let (dir_segs, base) = split_rel_file_for(rel_file, cfg!(windows))?;
    let canon_root = fs::canonicalize(wiki_dir).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            WikiWriteError::MissingWikiDir(
                t("위키 폴더가 없습니다.", "Wiki folder does not exist.").to_string(),
            )
        } else {
            WikiWriteError::Permission(crate::dialog::clean(&e.to_string()))
        }
    })?;
    let mut cur = canon_root.clone();
    for seg in &dir_segs {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(m) if is_link_or_reparse(&m) => {
                return Err(WikiWriteError::Unsafe(
                    t(
                        "위키 안의 심볼릭 링크는 편집할 수 없습니다.",
                        "Symlinks inside wiki cannot be edited.",
                    )
                    .to_string(),
                ));
            }
            Ok(m) if !m.file_type().is_dir() => {
                return Err(WikiWriteError::Unsafe(
                    t(
                        "위키 경로가 폴더가 아닙니다.",
                        "Wiki path is not a directory.",
                    )
                    .to_string(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Err(WikiWriteError::MissingPage(
                    t("위키 문서가 없습니다.", "Wiki page does not exist.").to_string(),
                ));
            }
            Err(e) => {
                return Err(WikiWriteError::Permission(crate::dialog::clean(
                    &e.to_string(),
                )));
            }
        }
    }
    let full = cur.join(&base);
    match fs::symlink_metadata(&full) {
        Ok(m) if is_link_or_reparse(&m) => {
            return Err(WikiWriteError::Unsafe(
                t(
                    "위키 안의 심볼릭 링크는 편집할 수 없습니다.",
                    "Symlinks inside wiki cannot be edited.",
                )
                .to_string(),
            ));
        }
        Ok(m) if !m.file_type().is_file() => {
            return Err(WikiWriteError::Unsafe(
                t("일반 파일이 아닙니다.", "Not a regular file.").to_string(),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(WikiWriteError::MissingPage(
                t("위키 문서가 없습니다.", "Wiki page does not exist.").to_string(),
            ));
        }
        Err(e) => {
            return Err(WikiWriteError::Permission(crate::dialog::clean(
                &e.to_string(),
            )));
        }
    }
    let (file, _) = match open_here(&full, &Asks::UNBIDDEN) {
        Ok(opened) => opened,
        Err(Refused::Io(e)) if e.kind() == io::ErrorKind::NotFound => {
            return Err(WikiWriteError::MissingPage(
                t("위키 문서가 없습니다.", "Wiki page does not exist.").to_string(),
            ));
        }
        Err(Refused::Io(e)) => {
            return Err(WikiWriteError::Permission(crate::dialog::clean(
                &e.to_string(),
            )));
        }
        Err(Refused::NotRegular) => {
            return Err(WikiWriteError::Unsafe(
                t("일반 파일이 아닙니다.", "Not a regular file.").to_string(),
            ));
        }
        Err(Refused::NotDownloaded) => {
            return Err(WikiWriteError::Other(crate::cloud::not_downloaded_note(
                false,
            )));
        }
    };
    let mut bytes = Vec::new();
    file.take(MAX_WIKI_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| WikiWriteError::Other(crate::dialog::clean(&e.to_string())))?;
    validate_wiki_write_bytes(&bytes)?;
    let stamp = local_wiki_stamp(&bytes);
    Ok(WikiEditPayload {
        bytes,
        stamp: WikiStamp::Existing(stamp),
    })
}

/// Write a local wiki page atomically with optimistic concurrency checking.
/// When `create_root_0700` is true (default `<config>/wiki`), creates `wiki_dir`
/// with mode `0700` if missing; otherwise returns `MissingWikiDir`.
pub fn local_wiki_write(
    wiki_dir: &Path,
    rel_file: &Path,
    bytes: &[u8],
    expect: &WikiStamp,
    create_root_0700: bool,
) -> Result<(), WikiWriteError> {
    validate_wiki_write_bytes(bytes)?;
    let (dir_segs, base) = split_rel_file_for(rel_file, cfg!(windows))?;
    if create_root_0700
        && matches!(fs::symlink_metadata(wiki_dir), Err(e) if e.kind() == io::ErrorKind::NotFound)
    {
        ensure_default_local_wiki_dir(wiki_dir)?;
    }
    let canon_root = fs::canonicalize(wiki_dir).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            WikiWriteError::MissingWikiDir(
                t("위키 폴더가 없습니다.", "Wiki folder does not exist.").to_string(),
            )
        } else {
            WikiWriteError::Permission(crate::dialog::clean(&e.to_string()))
        }
    })?;
    check_local_dir_not_world_writable(&canon_root)?;

    let mut cur = canon_root.clone();
    for seg in &dir_segs {
        cur.push(seg);
        match fs::symlink_metadata(&cur) {
            Ok(m) if is_link_or_reparse(&m) => {
                return Err(WikiWriteError::Unsafe(
                    t(
                        "위키 안의 심볼릭 링크에는 저장하지 않습니다.",
                        "Refused to write through a symlink inside wiki_dir.",
                    )
                    .to_string(),
                ));
            }
            Ok(m) if !m.file_type().is_dir() => {
                return Err(WikiWriteError::Unsafe(
                    t(
                        "위키 경로가 폴더가 아닙니다.",
                        "Wiki path is not a directory.",
                    )
                    .to_string(),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                #[cfg(unix)]
                let heir = crate::platform::Heir::of(cur.parent().unwrap_or(&canon_root));
                fs::create_dir(&cur).map_err(|e| {
                    WikiWriteError::Permission(crate::dialog::clean(&e.to_string()))
                })?;
                #[cfg(unix)]
                give_dir_to_heir(&cur, &heir);
            }
            Err(e) => {
                return Err(WikiWriteError::Permission(crate::dialog::clean(
                    &e.to_string(),
                )));
            }
        }
        check_local_dir_not_world_writable(&cur)?;
    }
    let expected_dir = dir_segs.iter().fold(canon_root, |acc, s| acc.join(s));
    let actual_dir = fs::canonicalize(&cur)
        .map_err(|e| WikiWriteError::Permission(crate::dialog::clean(&e.to_string())))?;
    if actual_dir != expected_dir {
        return Err(WikiWriteError::Unsafe(
            t(
                "위키 안의 심볼릭 링크에는 저장하지 않습니다.",
                "Refused to write through a symlink inside wiki_dir.",
            )
            .to_string(),
        ));
    }

    let target = actual_dir.join(&base);
    #[cfg(unix)]
    let mut existing_owner: Option<(u32, u32)> = None;
    match fs::symlink_metadata(&target) {
        Ok(m) if is_link_or_reparse(&m) => {
            return Err(WikiWriteError::Unsafe(
                t(
                    "위키 안의 심볼릭 링크에는 저장하지 않습니다.",
                    "Refused to write through a symlink inside wiki_dir.",
                )
                .to_string(),
            ));
        }
        Ok(m) if m.file_type().is_dir() => {
            return Err(WikiWriteError::Unsafe(
                t(
                    "같은 이름의 폴더가 있어 저장할 수 없습니다.",
                    "Cannot save: a directory exists at the target path.",
                )
                .to_string(),
            ));
        }
        Ok(m) if !m.file_type().is_file() => {
            return Err(WikiWriteError::Unsafe(
                t("일반 파일이 아닙니다.", "Target is not a regular file.").to_string(),
            ));
        }
        Ok(m) => {
            if matches!(expect, WikiStamp::MustNotExist) {
                return Err(WikiWriteError::Conflict(
                    t(
                        "같은 폴더의 위키 문서가 이미 생성되었습니다.",
                        "A wiki page for this folder was already created.",
                    )
                    .to_string(),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                existing_owner = Some((m.uid(), m.gid()));
            }
            #[cfg(not(unix))]
            let _ = m;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if matches!(expect, WikiStamp::Existing(_)) {
                return Err(WikiWriteError::Conflict(
                    t(
                        "편집하는 동안 다른 사람이 이 문서를 수정하거나 삭제했습니다.",
                        "Someone else changed or deleted this page while you were editing.",
                    )
                    .to_string(),
                ));
            }
        }
        Err(e) => {
            return Err(WikiWriteError::Permission(crate::dialog::clean(
                &e.to_string(),
            )));
        }
    }

    // Create private temp file in the same directory using `create_new(true)`.
    // When root edits an existing page, preserve the page's own owner/group;
    // when root creates a new page, inherit the folder's owner/group via Heir.
    #[cfg(unix)]
    let page_owner: Option<(u32, u32)> = {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        let folder_owner = fs::metadata(&actual_dir)
            .map(|m| (m.uid(), m.gid()))
            .unwrap_or((0, 0));
        local_page_owner_for(euid, existing_owner, folder_owner)
    };
    let mut tmp_path = None;
    let pid = std::process::id();
    for attempt in 0..64u32 {
        let candidate = actual_dir.join(format!(".hdir-wiki.{pid}.{attempt}.tmp"));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        match opts.open(&candidate) {
            Ok(mut f) => {
                #[cfg(unix)]
                if let Some((uid, gid)) = page_owner {
                    let _ = std::os::unix::fs::fchown(&f, Some(uid), Some(gid));
                }
                if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
                    let _ = fs::remove_file(&candidate);
                    return Err(WikiWriteError::Other(crate::dialog::clean(&e.to_string())));
                }
                tmp_path = Some(candidate);
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(WikiWriteError::Permission(crate::dialog::clean(
                    &e.to_string(),
                )));
            }
        }
    }
    let tmp = tmp_path.ok_or_else(|| {
        WikiWriteError::Other(
            t(
                "임시 파일을 만들지 못했습니다.",
                "Could not create temp file.",
            )
            .to_string(),
        )
    })?;

    struct RemoveGuard(Option<PathBuf>);
    impl Drop for RemoveGuard {
        fn drop(&mut self) {
            if let Some(p) = self.0.take() {
                let _ = fs::remove_file(p);
            }
        }
    }
    let mut guard = RemoveGuard(Some(tmp.clone()));

    match expect {
        WikiStamp::MustNotExist => match crate::fs_ops::rename_noreplace(&tmp, &target) {
            Ok(()) => {
                guard.0 = None;
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(WikiWriteError::Conflict(
                t(
                    "같은 폴더의 위키 문서가 이미 생성되었습니다.",
                    "A wiki page for this folder was already created.",
                )
                .to_string(),
            )),
            Err(e) => Err(WikiWriteError::Permission(crate::dialog::clean(
                &e.to_string(),
            ))),
        },
        WikiStamp::Existing(expected_stamp) => {
            let current = local_wiki_read_for_edit(wiki_dir, rel_file)?;
            if current.stamp != WikiStamp::Existing(expected_stamp.clone()) {
                return Err(WikiWriteError::Conflict(
                    t(
                        "편집하는 동안 다른 사람이 이 문서를 수정했습니다.",
                        "Someone else changed this page while you were editing.",
                    )
                    .to_string(),
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(m) = fs::symlink_metadata(&target) {
                    let clean_mode = m.permissions().mode() & 0o666;
                    fs::set_permissions(&tmp, fs::Permissions::from_mode(clean_mode)).map_err(
                        |e| WikiWriteError::Permission(crate::dialog::clean(&e.to_string())),
                    )?;
                }
            }
            fs::rename(&tmp, &target)
                .map_err(|e| WikiWriteError::Permission(crate::dialog::clean(&e.to_string())))?;
            guard.0 = None;
            Ok(())
        }
    }
}

/// Delete a local wiki page by moving it to the trash via `trash_fn` (so tests
/// never touch the real system trash), after verifying symlinks and optimistic
/// concurrency stamp. Never cleans up empty parent directories.
pub fn local_wiki_delete(
    wiki_dir: &Path,
    rel_file: &Path,
    expect: &[u8],
    trash_fn: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), WikiWriteError> {
    let current = local_wiki_read_for_edit(wiki_dir, rel_file)?;
    if current.stamp != WikiStamp::Existing(expect.to_vec()) {
        return Err(WikiWriteError::Conflict(
            t(
                "삭제 확인 중 다른 사람이 이 문서를 수정했습니다.",
                "Someone else changed this page before deletion.",
            )
            .to_string(),
        ));
    }
    let (dir_segs, base) = split_rel_file_for(rel_file, cfg!(windows))?;
    let canon_root = fs::canonicalize(wiki_dir)
        .map_err(|e| WikiWriteError::Permission(crate::dialog::clean(&e.to_string())))?;
    let full = dir_segs
        .iter()
        .fold(canon_root, |acc, s| acc.join(s))
        .join(base);
    trash_fn(&full).map_err(WikiWriteError::Other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{RemoteOs, SshTarget};
    use crate::session::{Cmd, CmdOutput};
    use std::ffi::OsString;
    use std::sync::{Arc, Mutex};

    type ReplyFn = Box<dyn Fn(&[OsString]) -> CmdOutput + Send + Sync>;

    struct FakeCmd {
        calls: Mutex<Vec<Vec<OsString>>>,
        reply: ReplyFn,
    }

    impl FakeCmd {
        fn new(f: impl Fn(&[OsString]) -> CmdOutput + Send + Sync + 'static) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                reply: Box::new(f),
            })
        }
    }

    impl Cmd for FakeCmd {
        fn run(&self, argv: &[OsString]) -> CmdOutput {
            self.calls.lock().unwrap().push(argv.to_vec());
            (self.reply)(argv)
        }
        fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
            self.run(argv)
        }
    }

    fn fake_session(cmd: Arc<FakeCmd>) -> RemoteSession {
        RemoteSession::new(
            "prod".into(),
            SshTarget {
                host: "ops@192.0.2.20".into(),
                port: None,
                control_path: PathBuf::new(),
            },
            RemoteOs::Linux,
            crate::remote::ScpMode::Legacy,
            cmd,
        )
    }

    /// Closed in a temp folder that is open to all, and still there and closed
    /// once nothing holds it any more.
    #[cfg(windows)]
    #[test]
    fn a_draft_is_closed_and_stays() {
        use crate::platform::test_lets_everyone_in as everyone;
        let (_t, temp) = crate::temp_copy::tests::open_temp();
        let (dir, file, held) = create_wiki_draft_in(&temp, "a", b"# draft").unwrap();
        assert!(!held.is_open() && !everyone(&dir) && !everyone(&file));
        assert!(fs::rename(&dir, temp.join("away")).is_err(), "held");
        drop(held);
        assert!(!everyone(&dir) && !everyone(&file));
        assert_eq!(fs::read(&file).unwrap(), b"# draft");
        crate::temp_copy::NO_RULES.set(true);
        let made = create_wiki_draft_in(&temp, "a", b"# draft");
        crate::temp_copy::NO_RULES.set(false);
        let (_, file, held) = made.unwrap();
        assert!(held.is_open() && everyone(&file));
    }

    #[test]
    fn remote_scan_handles_nul_records_newlines_partial_errors_cap_missing_and_denied() {
        // 1. NUL-delimited output: filename with a newline is cleanly ignored
        // without corrupting the valid records around it!
        let mut out = Vec::new();
        out.extend_from_slice(b"./index.md\0");
        out.extend_from_slice(b"./pages/etc/bad\nname.md\0");
        out.extend_from_slice(b"./pages/etc/nginx.md\0");
        out.extend_from_slice(b"./pages/srv/myapp.md\0");

        let parsed = parse_remote_scan(
            Some(1),
            &out,
            b"find: './pages/secret': Permission denied\n",
        );
        let ScanOutcome::Ready(idx) = parsed else {
            panic!("expected Ready on partial find error, got {parsed:?}");
        };
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.scan_errors, 1);
        assert!(!idx.truncated);
        assert!(idx.resolve(Path::new("/etc/nginx")).is_some());
        assert!(idx.resolve(Path::new("/srv/myapp")).is_some());

        // 2. Cap over 2,000 pages marks `truncated = true` and keeps 2,000.
        let mut many = Vec::new();
        for i in 0..(MAX_WIKI_PAGES + 5) {
            many.extend_from_slice(format!("./pages/dir/p{i:04}.md\0").as_bytes());
        }
        let ScanOutcome::Ready(capped) = parse_remote_scan(Some(0), &many, b"") else {
            panic!("expected Ready");
        };
        assert_eq!(capped.len(), MAX_WIKI_PAGES);
        assert!(capped.truncated);

        // 3. Missing directory (exit 0, empty stdout) -> quietly empty Ready.
        let ScanOutcome::Ready(empty) = parse_remote_scan(Some(0), b"", b"") else {
            panic!("expected empty Ready");
        };
        assert!(empty.is_empty());
        assert!(!empty.truncated);
        assert_eq!(empty.scan_errors, 0);

        // 4. Permission denied on root wiki_dir (exit 22) -> Denied with reason.
        let denied = parse_remote_scan(
            Some(EXIT_DENIED),
            b"",
            b"ls: cannot open directory '.': Permission denied\n",
        );
        assert!(matches!(denied, ScanOutcome::Denied(msg) if msg.contains("Permission denied")));

        // 5. Through FakeCmd session: script uses `-print0` and `cd -P`.
        let cmd = FakeCmd::new(|_| CmdOutput {
            code: Some(0),
            stdout: b"./index.md\0./pages/srv/web.md\0".to_vec(),
            stderr: Vec::new(),
        });
        let session = fake_session(Arc::clone(&cmd));
        let cancel = AtomicBool::new(false);
        let res = scan_remote(&session, Path::new("~/shared wiki"), &cancel);
        let ScanOutcome::Ready(r_idx) = res else {
            panic!("expected Ready");
        };
        assert_eq!(r_idx.len(), 2);
        let calls = cmd.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let last_arg = calls[0].last().unwrap().to_string_lossy();
        assert!(
            last_arg.contains("-print0"),
            "must use NUL delimiter: {last_arg}"
        );
        assert!(
            last_arg.contains("cd -P"),
            "must follow symlinked wiki_dir: {last_arg}"
        );
    }

    #[test]
    fn text_of_windows_programs_is_read_or_told() {
        let told = |bytes: &[u8]| match decode_windows_doc(bytes) {
            ReadOutcome::Doc(doc) => Ok(doc.clean_source.clone()),
            ReadOutcome::Error(why) => Err(why),
            ReadOutcome::Missing => unreachable!(),
        };
        assert_eq!(told(b"\xef\xbb\xbf# a\n").unwrap().trim(), "# a");
        assert!(told(b"\xff\xfe#\0 \0a\0").unwrap_err().contains("UTF-16"));
        assert!(told(b"\xfe\xff\0#\0 \0a").unwrap_err().contains("UTF-16"));
        // `# 제목` in the code page of a Korean Windows
        let korean = b"# \xc1\xa6\xb8\xf1\n";
        assert!(told(korean).unwrap_err().contains("UTF-8"));
        // also where nearly all of it is ASCII
        let long = [&b"command --option\n".repeat(300)[..], korean].concat();
        assert!(told(&long).unwrap_err().contains("UTF-8"));
        // one damaged character in a page is no reason to hide the page
        let mut page = "내용 ".repeat(100).into_bytes();
        page.push(0xc1);
        assert!(told(&page).is_ok());
        // other servers and this computer show what they did
        let shown = decode_doc_bytes(korean);
        assert!(matches!(shown, ReadOutcome::Doc(_)));
    }

    #[cfg(unix)]
    #[test]
    fn remote_scan_cmd_executed_on_real_sh_handles_symlink_wiki_dir_missing_and_partial_error() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::process::Command;

        let tmp = tempfile::tempdir().unwrap();
        let real_wiki = tmp.path().join("real_wiki");
        fs::create_dir_all(real_wiki.join("pages/etc")).unwrap();
        fs::write(real_wiki.join("index.md"), "# Server").unwrap();
        fs::write(real_wiki.join("pages/etc/nginx.md"), "# Nginx").unwrap();

        // Symlinked wiki_dir -> real_wiki
        let link_wiki = tmp.path().join("wiki_link");
        symlink(&real_wiki, &link_wiki).unwrap();

        let run_sh = |p: &Path| {
            let script = remote_scan_cmd(&remote_bytes(p.as_os_str()));
            let out = Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(script).unwrap())
                .output()
                .unwrap();
            parse_remote_scan(out.status.code(), &out.stdout, &out.stderr)
        };

        // 1. Symlinked wiki_dir works
        let ScanOutcome::Ready(idx) = run_sh(&link_wiki) else {
            panic!("symlinked wiki_dir must succeed");
        };
        assert_eq!(idx.len(), 2);
        assert!(idx.resolve(Path::new("/etc/nginx")).is_some());

        // 2. Missing wiki_dir returns quietly empty index
        let missing = tmp.path().join("does_not_exist");
        let ScanOutcome::Ready(empty) = run_sh(&missing) else {
            panic!("missing wiki_dir must be quietly empty");
        };
        assert!(empty.is_empty());

        // 3. Partial permission error on a subfolder keeps readable pages
        // (skip chmod assertions when running tests as root).
        let is_root = Command::new("id")
            .arg("-u")
            .output()
            .ok()
            .is_some_and(|o| o.stdout.trim_ascii() == b"0");
        if !is_root {
            let locked_sub = real_wiki.join("pages/locked");
            fs::create_dir_all(&locked_sub).unwrap();
            fs::write(locked_sub.join("secret.md"), "# Secret").unwrap();
            fs::set_permissions(&locked_sub, fs::Permissions::from_mode(0o000)).unwrap();

            let outcome = run_sh(&link_wiki);
            // Restore permissions immediately so tempdir cleanup always succeeds!
            let _ = fs::set_permissions(&locked_sub, fs::Permissions::from_mode(0o700));
            let ScanOutcome::Ready(partial) = outcome else {
                panic!("partial subfolder error must still return Ready");
            };
            assert_eq!(partial.len(), 2);
            assert!(partial.scan_errors >= 1);

            // Root wiki_dir completely unreadable -> Denied
            let denied_dir = tmp.path().join("denied_wiki");
            fs::create_dir_all(&denied_dir).unwrap();
            fs::set_permissions(&denied_dir, fs::Permissions::from_mode(0o000)).unwrap();
            let denied_out = run_sh(&denied_dir);
            let _ = fs::set_permissions(&denied_dir, fs::Permissions::from_mode(0o700));
            assert!(
                matches!(denied_out, ScanOutcome::Denied(_)),
                "unreadable root wiki_dir must report Denied: {denied_out:?}"
            );
        }
    }

    #[test]
    fn local_scan_and_read_handle_missing_cap_truncation_symlinks_and_fifo() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("no_wiki");
        let ScanOutcome::Ready(empty) = scan_local_with(&missing, false, NameRule::EXACT) else {
            panic!("missing local wiki_dir must be quietly empty");
        };
        assert!(empty.is_empty());

        let wiki = tmp.path().join("wiki");
        fs::create_dir_all(wiki.join("pages/srv")).unwrap();
        fs::write(wiki.join("index.md"), "# Root\n\n개요").unwrap();
        let big = format!("# Big\n\n{}", "가나다라마바사\n".repeat(20_000));
        assert!(big.len() > MAX_WIKI_BYTES);
        fs::write(wiki.join("pages/srv/big.md"), &big).unwrap();

        let ScanOutcome::Ready(idx) = scan_local_with(&wiki, false, NameRule::EXACT) else {
            panic!("expected Ready");
        };
        assert_eq!(idx.len(), 2);

        match read_local(&wiki, Path::new("pages/srv/big.md")) {
            ReadOutcome::Doc(doc) => {
                assert!(doc.truncated, "oversized doc must be marked truncated");
                assert_eq!(doc.title.as_deref(), Some("Big"));
            }
            other => panic!("expected truncated Doc, got {other:?}"),
        }

        #[cfg(unix)]
        {
            use std::ffi::CString;
            use std::os::unix::ffi::OsStrExt;
            use std::os::unix::fs::symlink;

            // Symlink inside `wiki_dir` is refused on read and ignored on scan.
            let outside = tmp.path().join("outside.md");
            fs::write(&outside, "# Outside").unwrap();
            symlink(&outside, wiki.join("pages/srv/link.md")).unwrap();
            let ScanOutcome::Ready(idx2) = scan_local_with(&wiki, false, NameRule::EXACT) else {
                panic!("expected Ready");
            };
            assert_eq!(idx2.len(), 2, "symlink inside pages/ must not be indexed");
            assert!(matches!(
                read_local(&wiki, Path::new("pages/srv/link.md")),
                ReadOutcome::Error(_)
            ));

            // Symlinked parent folder inside `pages/` is ALSO refused by both
            // `read_local` and `remote_read_cmd` (while symlinked `wiki_dir`
            // itself is allowed).
            let outside_dir = tmp.path().join("outside_dir");
            fs::create_dir_all(&outside_dir).unwrap();
            fs::write(outside_dir.join("secret.md"), "# Secret").unwrap();
            symlink(&outside_dir, wiki.join("pages/linked_parent")).unwrap();
            assert!(matches!(
                read_local(&wiki, Path::new("pages/linked_parent/secret.md")),
                ReadOutcome::Error(_)
            ));

            let wiki_link = tmp.path().join("wiki_root_link");
            symlink(&wiki, &wiki_link).unwrap();
            let run_read_sh = |dir: &Path, rel: &Path| {
                let script = remote_read_cmd(&remote_bytes(dir.as_os_str()), rel);
                std::process::Command::new("sh")
                    .arg("-c")
                    .arg(String::from_utf8(script).unwrap())
                    .output()
                    .unwrap()
            };
            // Symlinked `wiki_dir` itself reading a regular page succeeds
            let ok_out = run_read_sh(&wiki_link, Path::new("index.md"));
            assert_eq!(ok_out.status.code(), Some(0));
            // Symlinked parent folder below `wiki_dir` exits EXIT_SYMLINK (26)
            let link_parent_out =
                run_read_sh(&wiki_link, Path::new("pages/linked_parent/secret.md"));
            assert_eq!(link_parent_out.status.code(), Some(EXIT_SYMLINK));
            // Symlinked leaf file below `wiki_dir` exits EXIT_SYMLINK (26)
            let link_leaf_out = run_read_sh(&wiki_link, Path::new("pages/srv/link.md"));
            assert_eq!(link_leaf_out.status.code(), Some(EXIT_SYMLINK));

            // FIFO inside `wiki_dir` returns NotRegular immediately without blocking!
            let fifo_path = wiki.join("pages/srv/fifo.md");
            let c_path = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
            let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
            assert!(matches!(
                read_local(&wiki, Path::new("pages/srv/fifo.md")),
                ReadOutcome::Error(_)
            ));
        }
    }

    #[test]
    fn remote_read_cmd_exact_bytes_for_two_folder_deep_page() {
        let rel = crate::wiki::folder_to_rel(Path::new("/etc/nginx"), false).unwrap();
        assert_eq!(rel.to_str(), Some("pages/etc/nginx.md"));
        let cmd = remote_read_cmd(b"/var/lib/hdir/wiki", &rel);
        let expected = format!(
            "unset CDPATH; LC_ALL=C; d='/var/lib/hdir/wiki'; cd -P -- \"$d\" || exit {EXIT_DENIED}\
; if [ -L 'pages' ]; then exit {EXIT_SYMLINK}; fi\
; if [ -L 'pages/etc' ]; then exit {EXIT_SYMLINK}; fi\
; if [ -L 'pages/etc/nginx.md' ]; then exit {EXIT_SYMLINK}; fi\
; f='pages/etc/nginx.md'; if [ ! -e \"$f\" ]; then \
if [ -L \"$f\" ]; then exit {EXIT_BROKEN_LINK}; fi; \
exit {EXIT_FILE_MISSING}; fi; \
if [ ! -f \"$f\" ]; then exit {EXIT_NOT_REGULAR}; fi; \
head -c {} -- \"$f\"",
            MAX_WIKI_BYTES + 1
        );
        assert_eq!(cmd, expected.as_bytes());
    }

    #[test]
    fn parse_remote_scan_treats_nonzero_empty_stdout_as_denied() {
        for code in [Some(1), Some(2), Some(127), Some(255), None] {
            assert!(
                matches!(
                    parse_remote_scan(code, b"", b"ssh failed\n"),
                    ScanOutcome::Denied(_)
                ),
                "exit {code:?} with empty stdout must be Denied, not empty Ready"
            );
        }
        assert!(matches!(
            parse_remote_scan(Some(0), b"", b""),
            ScanOutcome::Ready(ref idx) if idx.is_empty()
        ));
        let capped = vec![b'a'; REMOTE_SCAN_MAX_BYTES];
        assert!(matches!(
            parse_remote_scan(Some(141), &capped, b""),
            ScanOutcome::Ready(ref idx) if idx.truncated
        ));
    }

    #[test]
    fn local_wiki_write_edit_delete_conflicts_hardlinks_symlinks_and_draft() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();

        // 1. Custom missing wiki_dir (create_root_0700 = false) -> MissingWikiDir
        let custom_missing = root.join("custom_missing");
        let err = local_wiki_write(
            &custom_missing,
            Path::new("pages/etc/nginx.md"),
            b"# Nginx\n",
            &WikiStamp::MustNotExist,
            false,
        )
        .unwrap_err();
        assert!(matches!(err, WikiWriteError::MissingWikiDir(_)));
        assert!(!custom_missing.exists());

        // 2. Default local wiki_dir (create_root_0700 = true) creates dir with 0700
        let wiki = root.join("default_wiki");
        local_wiki_write(
            &wiki,
            Path::new("pages/etc/nginx.md"),
            b"# Nginx v1\n",
            &WikiStamp::MustNotExist,
            true,
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&wiki).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "default local wiki_dir must be 0700");
        }

        // 3. Second MustNotExist create -> Conflict (never overwrites!)
        let dup = local_wiki_write(
            &wiki,
            Path::new("pages/etc/nginx.md"),
            b"# Overwrite\n",
            &WikiStamp::MustNotExist,
            false,
        )
        .unwrap_err();
        assert!(matches!(dup, WikiWriteError::Conflict(_)));
        assert_eq!(
            fs::read(wiki.join("pages/etc/nginx.md")).unwrap(),
            b"# Nginx v1\n"
        );

        // 4. Read-for-edit, edit with valid stamp, then stale stamp -> Conflict
        let payload = local_wiki_read_for_edit(&wiki, Path::new("pages/etc/nginx.md")).unwrap();
        assert_eq!(payload.bytes, b"# Nginx v1\n");
        let stale_stamp = payload.stamp.clone();

        local_wiki_write(
            &wiki,
            Path::new("pages/etc/nginx.md"),
            b"# Nginx v2\n",
            &payload.stamp,
            false,
        )
        .unwrap();
        assert_eq!(
            fs::read(wiki.join("pages/etc/nginx.md")).unwrap(),
            b"# Nginx v2\n"
        );

        let conflict = local_wiki_write(
            &wiki,
            Path::new("pages/etc/nginx.md"),
            b"# Stale\n",
            &stale_stamp,
            false,
        )
        .unwrap_err();
        assert!(matches!(conflict, WikiWriteError::Conflict(_)));
        assert_eq!(
            fs::read(wiki.join("pages/etc/nginx.md")).unwrap(),
            b"# Nginx v2\n"
        );

        // 5. Hard link (nlink == 2) MUST be editable via atomic rename; other link keeps old content
        let snapshot = root.join("snapshot_copy.md");
        fs::hard_link(wiki.join("pages/etc/nginx.md"), &snapshot).unwrap();
        let payload2 = local_wiki_read_for_edit(&wiki, Path::new("pages/etc/nginx.md")).unwrap();
        local_wiki_write(
            &wiki,
            Path::new("pages/etc/nginx.md"),
            b"# Nginx v3\n",
            &payload2.stamp,
            false,
        )
        .unwrap();
        assert_eq!(
            fs::read(wiki.join("pages/etc/nginx.md")).unwrap(),
            b"# Nginx v3\n"
        );
        assert_eq!(
            fs::read(&snapshot).unwrap(),
            b"# Nginx v2\n",
            "other hard link must retain old content after atomic replace"
        );

        // 6. Validation: >256 KiB and invalid UTF-8 rejected
        let big = vec![b'a'; MAX_WIKI_BYTES + 1];
        assert!(matches!(
            validate_wiki_write_bytes(&big),
            Err(WikiWriteError::TooLarge(_))
        ));
        assert!(matches!(
            validate_wiki_write_bytes(&[0xff, 0xfe]),
            Err(WikiWriteError::InvalidUtf8(_))
        ));

        // 7. Delete: stale stamp refused; valid stamp calls injected trash_fn and keeps empty parent dirs
        let trashed: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let trash_shim = |p: &Path| {
            trashed.lock().unwrap().push(p.to_path_buf());
            fs::remove_file(p).map_err(|e| e.to_string())
        };
        let WikiStamp::Existing(stale_bytes) = stale_stamp else {
            unreachable!()
        };
        assert!(matches!(
            local_wiki_delete(
                &wiki,
                Path::new("pages/etc/nginx.md"),
                &stale_bytes,
                &trash_shim
            ),
            Err(WikiWriteError::Conflict(_))
        ));
        assert!(trashed.lock().unwrap().is_empty());

        let payload3 = local_wiki_read_for_edit(&wiki, Path::new("pages/etc/nginx.md")).unwrap();
        let WikiStamp::Existing(good_stamp) = payload3.stamp else {
            unreachable!()
        };
        local_wiki_delete(
            &wiki,
            Path::new("pages/etc/nginx.md"),
            &good_stamp,
            &trash_shim,
        )
        .unwrap();
        assert_eq!(trashed.lock().unwrap().len(), 1);
        assert!(!wiki.join("pages/etc/nginx.md").exists());
        assert!(
            wiki.join("pages/etc").is_dir(),
            "delete must NOT clean up empty parent folders"
        );

        // 8. Persistent draft survives without any TempDir drop (rooted in test tempdir!)
        let (draft_dir, draft_file, held) =
            create_wiki_draft_in(&root, "etc-nginx", b"# Unsaved\n").unwrap();
        assert!(!held.is_open());
        drop(held);
        assert!(draft_file.exists());
        assert_eq!(fs::read(&draft_file).unwrap(), b"# Unsaved\n");
        let _ = fs::remove_dir_all(&draft_dir);

        // 9. Windows path validation: refuses `:`, device names (incl. CONIN$, CONOUT$, superscript digits), trailing `.`/` `
        for bad in [
            "pages/a:b/x.md",
            "pages/CON/x.md",
            "pages/CONIN$/x.md",
            "pages/CONOUT$.md",
            "pages/nul.md",
            "pages/COM1.md",
            "pages/COM\u{00b9}.md",
            "pages/LPT\u{00b2}/x.md",
            "pages/LPT9/x.md",
            "pages/dir./x.md",
            "pages/dir /x.md",
        ] {
            assert!(
                matches!(
                    split_rel_file_for(Path::new(bad), true),
                    Err(WikiWriteError::Unsafe(_))
                ),
                "Windows path validation must refuse {bad}"
            );
        }
        assert!(split_rel_file_for(Path::new("pages/etc/nginx.md"), true).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn remote_wiki_shell_scripts_create_edit_delete_conflicts_and_guards() {
        use std::io::Write as _;
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::process::{Command, Stdio};

        let host_os = if cfg!(target_os = "macos") || cfg!(target_os = "freebsd") {
            RemoteOs::Bsd
        } else {
            RemoteOs::Linux
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let wiki = root.join("wiki");

        let run_sh = |script: Vec<u8>, stdin_bytes: Option<&[u8]>| {
            let mut cmd = Command::new("sh");
            cmd.arg("-c")
                .arg(String::from_utf8(script).unwrap())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if stdin_bytes.is_some() {
                cmd.stdin(Stdio::piped());
            } else {
                cmd.stdin(Stdio::null());
            }
            let mut child = cmd.spawn().unwrap();
            if let Some(data) = stdin_bytes {
                child.stdin.take().unwrap().write_all(data).unwrap();
            }
            child.wait_with_output().unwrap()
        };

        // 1. Missing wiki_dir on server -> EXIT_WIKI_DIR_MISSING with admin install hint
        let missing_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            5,
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        let out = run_sh(missing_cmd, Some(b"# Hi\n"));
        assert_eq!(out.status.code(), Some(EXIT_WIKI_DIR_MISSING));
        let err = parse_remote_write(out.status.code(), &out.stderr, &wiki).unwrap_err();
        assert!(matches!(err, WikiWriteError::MissingWikiDir(_)));
        assert!(err.message().contains("sudo install -d -m 2775 -g <group>"));

        // 2. Create 0700 wiki_dir, write new page via stdin
        fs::create_dir(&wiki).unwrap();
        fs::set_permissions(&wiki, fs::Permissions::from_mode(0o700)).unwrap();
        let create_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            b"# Remote v1\n".len(),
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        let out = run_sh(create_cmd, Some(b"# Remote v1\n"));
        assert_eq!(
            out.status.code(),
            Some(0),
            "create failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            fs::read(wiki.join("pages/etc/nginx.md")).unwrap(),
            b"# Remote v1\n"
        );

        // 3. Second MustNotExist create -> EXIT_EXISTS
        let dup_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            b"# Dup\n".len(),
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        let out = run_sh(dup_cmd, Some(b"# Dup\n"));
        assert_eq!(out.status.code(), Some(EXIT_EXISTS));

        // 4. Read for edit -> stamp + raw bytes, update with valid stamp, reject stale stamp
        let read_cmd = remote_wiki_read_for_edit_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
        )
        .unwrap();
        let out = run_sh(read_cmd, None);
        assert_eq!(
            out.status.code(),
            Some(0),
            "read_for_edit failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let payload =
            parse_remote_read_for_edit(out.status.code(), &out.stdout, &out.stderr, &wiki).unwrap();
        assert_eq!(payload.bytes, b"# Remote v1\n");

        let edit_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            b"# Remote v2\n".len(),
            &payload.stamp,
        )
        .unwrap();
        let out = run_sh(edit_cmd, Some(b"# Remote v2\n"));
        assert_eq!(
            out.status.code(),
            Some(0),
            "edit failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            fs::read(wiki.join("pages/etc/nginx.md")).unwrap(),
            b"# Remote v2\n"
        );

        // Stale stamp -> EXIT_CHANGED
        let stale_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            b"# Stale\n".len(),
            &payload.stamp,
        )
        .unwrap();
        let out = run_sh(stale_cmd, Some(b"# Stale\n"));
        assert_eq!(out.status.code(), Some(EXIT_CHANGED));
        assert_eq!(
            fs::read(wiki.join("pages/etc/nginx.md")).unwrap(),
            b"# Remote v2\n"
        );

        // 5. Hard link (nlink == 2) allowed via atomic mv; other link keeps old content
        let hard = root.join("snap.md");
        fs::hard_link(wiki.join("pages/etc/nginx.md"), &hard).unwrap();
        let read2 = remote_wiki_read_for_edit_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
        )
        .unwrap();
        let out = run_sh(read2, None);
        let payload2 =
            parse_remote_read_for_edit(out.status.code(), &out.stdout, &out.stderr, &wiki).unwrap();
        let edit2 = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            b"# Remote v3\n".len(),
            &payload2.stamp,
        )
        .unwrap();
        let out = run_sh(edit2, Some(b"# Remote v3\n"));
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(fs::read(&hard).unwrap(), b"# Remote v2\n");

        // 6. Symlink below wiki_dir -> EXIT_SYMLINK
        let outside = root.join("outside.md");
        fs::write(&outside, "# Outside\n").unwrap();
        symlink(&outside, wiki.join("pages/etc/link.md")).unwrap();
        let sym_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/link.md"),
            b"# Nope\n".len(),
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        assert_eq!(
            run_sh(sym_cmd, Some(b"# Nope\n")).status.code(),
            Some(EXIT_SYMLINK)
        );

        // 7. Target is a directory -> EXIT_IS_DIR (never mv into it!)
        fs::create_dir(wiki.join("pages/etc/dirpage.md")).unwrap();
        let dir_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/dirpage.md"),
            b"# Nope\n".len(),
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        assert_eq!(
            run_sh(dir_cmd, Some(b"# Nope\n")).status.code(),
            Some(EXIT_IS_DIR)
        );

        // 8. World-writable wiki_dir (0777 / 1777) -> EXIT_WORLD_WRITABLE
        let world_wiki = root.join("world_wiki");
        fs::create_dir(&world_wiki).unwrap();
        fs::set_permissions(&world_wiki, fs::Permissions::from_mode(0o1777)).unwrap();
        let world_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(world_wiki.as_os_str()),
            Path::new("index.md"),
            b"# Nope\n".len(),
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        assert_eq!(
            run_sh(world_cmd, Some(b"# Nope\n")).status.code(),
            Some(EXIT_WORLD_WRITABLE)
        );

        // 9. Delete: stale stamp -> EXIT_CHANGED; valid stamp -> deletes file, keeps empty parent dir
        let WikiStamp::Existing(stale_s) = payload.stamp else {
            unreachable!()
        };
        let del_stale = remote_wiki_delete_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            &stale_s,
        )
        .unwrap();
        assert_eq!(run_sh(del_stale, None).status.code(), Some(EXIT_CHANGED));

        let read3 = remote_wiki_read_for_edit_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
        )
        .unwrap();
        let out = run_sh(read3, None);
        let payload3 =
            parse_remote_read_for_edit(out.status.code(), &out.stdout, &out.stderr, &wiki).unwrap();
        let WikiStamp::Existing(good_s) = payload3.stamp else {
            unreachable!()
        };
        let del_ok = remote_wiki_delete_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            &good_s,
        )
        .unwrap();
        assert_eq!(run_sh(del_ok, None).status.code(), Some(0));
        assert!(!wiki.join("pages/etc/nginx.md").exists());
        assert!(wiki.join("pages/etc").is_dir());
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "set HDIR_DOCKER_TESTS=1 to run throwaway docker containers with real users"]
    fn docker_two_real_users_dash_and_busybox_sh() {
        if std::env::var_os("HDIR_DOCKER_TESTS").is_none() {
            return;
        }
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let cases = [
            (
                "debian:bookworm-slim",
                "/bin/dash",
                "groupadd ops && useradd -m -G ops alice && useradd -m -G ops bob && useradd -m mallory",
            ),
            (
                "alpine:3.21",
                "/bin/sh",
                "addgroup ops && adduser -D alice && addgroup alice ops && adduser -D bob && addgroup bob ops && adduser -D mallory",
            ),
        ];

        for (image, shell, user_setup) in cases {
            // Start one throwaway container per shell and run all commands inside it.
            let cid_out = Command::new("docker")
                .args(["run", "-d", "--rm", image, "sleep", "120"])
                .output()
                .expect("docker run failed");
            assert!(
                cid_out.status.success(),
                "docker run {image} failed: {}",
                String::from_utf8_lossy(&cid_out.stderr)
            );
            let cid = String::from_utf8(cid_out.stdout)
                .unwrap()
                .trim()
                .to_string();

            struct KillContainer(String);
            impl Drop for KillContainer {
                fn drop(&mut self) {
                    let _ = Command::new("docker").args(["rm", "-f", &self.0]).output();
                }
            }
            let _cleanup = KillContainer(cid.clone());

            let exec_root = |cmd_str: &str| {
                let out = Command::new("docker")
                    .args(["exec", &cid, shell, "-c", cmd_str])
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "[{image}] setup failed: {}\nstderr={}",
                    cmd_str,
                    String::from_utf8_lossy(&out.stderr)
                );
                out
            };

            exec_root(user_setup);
            exec_root(
                "mkdir -p /srv/w2775 /srv/w2770 /srv/w1775 /srv/w1777 && \
                 chown root:ops /srv/w2775 /srv/w2770 /srv/w1775 /srv/w1777 && \
                 chmod 2775 /srv/w2775 && chmod 2770 /srv/w2770 && \
                 chmod 1775 /srv/w1775 && chmod 1777 /srv/w1777",
            );

            let exec_as = |user: &str, script: Vec<u8>, stdin_bytes: Option<&[u8]>| {
                let mut cmd = Command::new("docker");
                cmd.args([
                    "exec",
                    "-i",
                    "-u",
                    user,
                    &cid,
                    shell,
                    "-c",
                    &String::from_utf8(script).unwrap(),
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
                if stdin_bytes.is_some() {
                    cmd.stdin(Stdio::piped());
                } else {
                    cmd.stdin(Stdio::null());
                }
                let mut child = cmd.spawn().unwrap();
                if let Some(data) = stdin_bytes {
                    child.stdin.take().unwrap().write_all(data).unwrap();
                }
                child.wait_with_output().unwrap()
            };

            // --- 1. 2775 shared dir ---
            let w2775 = b"/srv/w2775";
            let p_nginx = Path::new("pages/etc/nginx.md");
            let c1 = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w2775,
                p_nginx,
                b"# Alice v1\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            let o = exec_as("alice", c1, Some(b"# Alice v1\n"));
            assert_eq!(
                o.status.code(),
                Some(0),
                "[{image}] 2775 alice create failed: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            let st = exec_root("stat -c '%a %G' /srv/w2775/pages/etc/nginx.md");
            assert_eq!(
                String::from_utf8_lossy(&st.stdout).trim(),
                "664 ops",
                "[{image}] 2775 new file must be 664 ops"
            );

            // bob reads and edits alice's page -> succeeds, preserves 664 ops
            let r_bob = remote_wiki_read_for_edit_cmd(&RemoteOs::Linux, w2775, p_nginx).unwrap();
            let o = exec_as("bob", r_bob, None);
            assert_eq!(o.status.code(), Some(0), "[{image}] 2775 bob read failed");
            let payload = parse_remote_read_for_edit(
                o.status.code(),
                &o.stdout,
                &o.stderr,
                Path::new("/srv/w2775"),
            )
            .unwrap();
            let e_bob = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w2775,
                p_nginx,
                b"# Bob v2\n".len(),
                &payload.stamp,
            )
            .unwrap();
            let o = exec_as("bob", e_bob, Some(b"# Bob v2\n"));
            assert_eq!(
                o.status.code(),
                Some(0),
                "[{image}] 2775 bob edit failed: {}",
                String::from_utf8_lossy(&o.stderr)
            );
            let st = exec_root("stat -c '%a %U:%G' /srv/w2775/pages/etc/nginx.md");
            assert_eq!(String::from_utf8_lossy(&st.stdout).trim(), "664 bob:ops");

            // mallory (outside ops) refused with EXIT_DIR_NOT_ALLOWED (30)
            let c_mal = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w2775,
                Path::new("pages/etc/mal.md"),
                b"# Mal\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            let o = exec_as("mallory", c_mal, Some(b"# Mal\n"));
            assert_eq!(
                o.status.code(),
                Some(EXIT_DIR_NOT_ALLOWED),
                "[{image}] 2775 mallory must get EXIT_DIR_NOT_ALLOWED"
            );

            // root edits bob's page:
            // - on Debian (GNU mv -fT): succeeds and preserves bob:ops ownership!
            // - on Alpine (BusyBox lacks mv -T/-h): refuses with EXIT_NO_SAFE_MV (39)!
            let r_root = remote_wiki_read_for_edit_cmd(&RemoteOs::Linux, w2775, p_nginx).unwrap();
            let o = exec_as("root", r_root, None);
            let p_root = parse_remote_read_for_edit(
                o.status.code(),
                &o.stdout,
                &o.stderr,
                Path::new("/srv/w2775"),
            )
            .unwrap();
            let e_root = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w2775,
                p_nginx,
                b"# Root v3\n".len(),
                &p_root.stamp,
            )
            .unwrap();
            let o = exec_as("root", e_root, Some(b"# Root v3\n"));
            if image.starts_with("alpine") {
                assert_eq!(
                    o.status.code(),
                    Some(EXIT_NO_SAFE_MV),
                    "[{image}] root in 2775 without mv -T/-h must refuse with EXIT_NO_SAFE_MV"
                );
            } else {
                assert_eq!(
                    o.status.code(),
                    Some(0),
                    "[{image}] 2775 root edit failed: {}",
                    String::from_utf8_lossy(&o.stderr)
                );
                let st = exec_root("stat -c '%a %U:%G' /srv/w2775/pages/etc/nginx.md");
                assert_eq!(
                    String::from_utf8_lossy(&st.stdout).trim(),
                    "664 bob:ops",
                    "[{image}] root edit must keep bob:ops owner & group"
                );
            }

            // root creates a new page -> gets folder group ops
            let c_root = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w2775,
                Path::new("pages/etc/rootnew.md"),
                b"# RootNew\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            let o = exec_as("root", c_root, Some(b"# RootNew\n"));
            assert_eq!(o.status.code(), Some(0));
            let st = exec_root("stat -c '%a %G' /srv/w2775/pages/etc/rootnew.md");
            assert_eq!(String::from_utf8_lossy(&st.stdout).trim(), "664 ops");

            // alice deletes bob's page with fresh stamp -> succeeds
            let r_al = remote_wiki_read_for_edit_cmd(&RemoteOs::Linux, w2775, p_nginx).unwrap();
            let o = exec_as("alice", r_al, None);
            let p_al = parse_remote_read_for_edit(
                o.status.code(),
                &o.stdout,
                &o.stderr,
                Path::new("/srv/w2775"),
            )
            .unwrap();
            let WikiStamp::Existing(st_al) = p_al.stamp else {
                unreachable!()
            };
            let d_al = remote_wiki_delete_cmd(&RemoteOs::Linux, w2775, p_nginx, &st_al).unwrap();
            let o = exec_as("alice", d_al, None);
            assert_eq!(
                o.status.code(),
                Some(0),
                "[{image}] 2775 alice delete failed: {}",
                String::from_utf8_lossy(&o.stderr)
            );

            // --- 2. 2770 group-only dir ---
            let w2770 = b"/srv/w2770";
            let p_cfg = Path::new("pages/app/cfg.md");
            let c2 = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w2770,
                p_cfg,
                b"# Private\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            let o = exec_as("alice", c2, Some(b"# Private\n"));
            assert_eq!(
                o.status.code(),
                Some(0),
                "[{image}] 2770 alice create failed"
            );
            let st = exec_root("stat -c '%a %G' /srv/w2770/pages/app/cfg.md");
            assert_eq!(
                String::from_utf8_lossy(&st.stdout).trim(),
                "660 ops",
                "[{image}] 2770 new file must be 660 ops"
            );
            let c_mal2 = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w2770,
                Path::new("pages/app/mal.md"),
                b"# Mal\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            let o = exec_as("mallory", c_mal2, Some(b"# Mal\n"));
            assert!(
                matches!(
                    o.status.code(),
                    Some(EXIT_DENIED) | Some(EXIT_DIR_NOT_ALLOWED)
                ),
                "[{image}] 2770 mallory must be denied, got {:?}",
                o.status.code()
            );

            // --- 3. 1775 sticky dir ---
            let w1775 = b"/srv/w1775";
            let c_al_st = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w1775,
                Path::new("index.md"),
                b"# StickyAlice\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            let o = exec_as("alice", c_al_st, Some(b"# StickyAlice\n"));
            assert_eq!(
                o.status.code(),
                Some(0),
                "[{image}] 1775 alice create failed"
            );

            let r_st =
                remote_wiki_read_for_edit_cmd(&RemoteOs::Linux, w1775, Path::new("index.md"))
                    .unwrap();
            let o = exec_as("bob", r_st, None);
            let p_st = parse_remote_read_for_edit(
                o.status.code(),
                &o.stdout,
                &o.stderr,
                Path::new("/srv/w1775"),
            )
            .unwrap();
            let e_bob_st = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w1775,
                Path::new("index.md"),
                b"# BobTry\n".len(),
                &p_st.stamp,
            )
            .unwrap();
            let o = exec_as("bob", e_bob_st, Some(b"# BobTry\n"));
            assert_eq!(
                o.status.code(),
                Some(EXIT_STICKY_OTHER_OWNER),
                "[{image}] 1775 bob edit of alice's page must return EXIT_STICKY_OTHER_OWNER"
            );
            let WikiStamp::Existing(st_bytes) = p_st.stamp else {
                unreachable!()
            };
            let d_bob_st =
                remote_wiki_delete_cmd(&RemoteOs::Linux, w1775, Path::new("index.md"), &st_bytes)
                    .unwrap();
            let o = exec_as("bob", d_bob_st, None);
            assert_eq!(
                o.status.code(),
                Some(EXIT_STICKY_OTHER_OWNER),
                "[{image}] 1775 bob delete of alice's page must return EXIT_STICKY_OTHER_OWNER"
            );

            // bob creates, edits, and deletes his OWN page in 1775 -> all succeed!
            let p_bob_own = Path::new("bob_own.md");
            let c_bob_own = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w1775,
                p_bob_own,
                b"# BobOwn v1\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            assert_eq!(
                exec_as("bob", c_bob_own, Some(b"# BobOwn v1\n"))
                    .status
                    .code(),
                Some(0),
                "[{image}] 1775 bob create own page failed"
            );
            let r_bob_own =
                remote_wiki_read_for_edit_cmd(&RemoteOs::Linux, w1775, p_bob_own).unwrap();
            let o = exec_as("bob", r_bob_own, None);
            let p_own = parse_remote_read_for_edit(
                o.status.code(),
                &o.stdout,
                &o.stderr,
                Path::new("/srv/w1775"),
            )
            .unwrap();
            let e_bob_own = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w1775,
                p_bob_own,
                b"# BobOwn v2\n".len(),
                &p_own.stamp,
            )
            .unwrap();
            assert_eq!(
                exec_as("bob", e_bob_own, Some(b"# BobOwn v2\n"))
                    .status
                    .code(),
                Some(0),
                "[{image}] 1775 bob edit own page failed"
            );
            let r_bob_own2 =
                remote_wiki_read_for_edit_cmd(&RemoteOs::Linux, w1775, p_bob_own).unwrap();
            let o = exec_as("bob", r_bob_own2, None);
            let p_own2 = parse_remote_read_for_edit(
                o.status.code(),
                &o.stdout,
                &o.stderr,
                Path::new("/srv/w1775"),
            )
            .unwrap();
            let WikiStamp::Existing(own_st) = p_own2.stamp else {
                unreachable!()
            };
            let d_bob_own =
                remote_wiki_delete_cmd(&RemoteOs::Linux, w1775, p_bob_own, &own_st).unwrap();
            assert_eq!(
                exec_as("bob", d_bob_own, None).status.code(),
                Some(0),
                "[{image}] 1775 bob delete own page failed"
            );

            // --- 4. 1777 world-writable dir ---
            let w1777 = b"/srv/w1777";
            let c_world = remote_wiki_write_cmd(
                &RemoteOs::Linux,
                w1777,
                Path::new("index.md"),
                b"# World\n".len(),
                &WikiStamp::MustNotExist,
            )
            .unwrap();
            let o = exec_as("alice", c_world, Some(b"# World\n"));
            assert_eq!(
                o.status.code(),
                Some(EXIT_WORLD_WRITABLE),
                "[{image}] 1777 must return EXIT_WORLD_WRITABLE"
            );

            // --- 5. Deterministic PATH-swap attacks as bob AND as root ---
            // (a) mktemp -d swapped to symlink to outside dir
            // (b) cksum swaps ../page to symlink to outside folder (no `t` may land there!)
            // (c) cksum swaps ../page to symlink to victim file (content/owner/mode untouched!)
            // (d) mkdir swaps `swaproot` to symlink to outside folder (no subdir created there!)
            exec_root(
                "printf 'VICTIM_SECRET\\n' > /srv/victim.txt && chown root:root /srv/victim.txt && chmod 0600 /srv/victim.txt && \
                 mkdir -p /srv/evil_dir /srv/fake_mktemp /srv/fake_cksum_dir /srv/fake_cksum_file /srv/fake_mkdir && \
                 chmod 0777 /srv/evil_dir && \
                 printf '#!/bin/sh\\np=$(/bin/mktemp \"$@\" 2>/dev/null || /usr/bin/mktemp \"$@\") || exit $?\\nrm -rf \"$p\" && ln -s /srv/evil_dir \"$p\"\\nprintf \"%%s\\\\n\" \"$p\"\\n' > /srv/fake_mktemp/mktemp && \
                 printf '#!/bin/sh\\nout=$(/usr/bin/cksum \"$@\" 2>/dev/null || /bin/cksum \"$@\") || exit $?\\nrm -f ../target.md && ln -s /srv/evil_dir ../target.md\\nprintf \"%%s\\\\n\" \"$out\"\\n' > /srv/fake_cksum_dir/cksum && \
                 printf '#!/bin/sh\\nout=$(/usr/bin/cksum \"$@\" 2>/dev/null || /bin/cksum \"$@\") || exit $?\\nrm -f ../target.md && ln -s /srv/victim.txt ../target.md\\nprintf \"%%s\\\\n\" \"$out\"\\n' > /srv/fake_cksum_file/cksum && \
                 printf '#!/bin/sh\\n/bin/mkdir \"$@\" 2>/dev/null || /usr/bin/mkdir \"$@\" || exit $?\\nif [ -d ./swaproot ]; then rm -rf ./swaproot && ln -s /srv/evil_dir ./swaproot; fi\\n' > /srv/fake_mkdir/mkdir && \
                 chmod 0755 /srv/fake_mktemp/mktemp /srv/fake_cksum_dir/cksum /srv/fake_cksum_file/cksum /srv/fake_mkdir/mkdir",
            );
            for attacker_victim_user in ["bob", "root"] {
                // (a) mktemp -d swap
                let swap_cmd = remote_wiki_write_cmd(
                    &RemoteOs::Linux,
                    w2775,
                    Path::new("pages/etc/swap.md"),
                    b"# Swapped\n".len(),
                    &WikiStamp::MustNotExist,
                )
                .unwrap();
                let mut wrapped = b"PATH=/srv/fake_mktemp:$PATH; export PATH; ".to_vec();
                wrapped.extend_from_slice(&swap_cmd);
                let o = exec_as(attacker_victim_user, wrapped, Some(b"# Swapped\n"));
                assert_ne!(
                    o.status.code(),
                    Some(0),
                    "[{image}] {attacker_victim_user} must refuse swapped staging dir"
                );

                // (b) & (c) cksum swaps ../target.md to symlink-to-folder / symlink-to-file
                for fake_dir in ["/srv/fake_cksum_dir", "/srv/fake_cksum_file"] {
                    exec_root(
                        "rm -f /srv/w2775/pages/etc/target.md && printf '# Init\\n' > /srv/w2775/pages/etc/target.md && chown bob:ops /srv/w2775/pages/etc/target.md && chmod 0664 /srv/w2775/pages/etc/target.md",
                    );
                    let r_t = remote_wiki_read_for_edit_cmd(
                        &RemoteOs::Linux,
                        w2775,
                        Path::new("pages/etc/target.md"),
                    )
                    .unwrap();
                    let ro = exec_as(attacker_victim_user, r_t, None);
                    let pt = parse_remote_read_for_edit(
                        ro.status.code(),
                        &ro.stdout,
                        &ro.stderr,
                        Path::new("/srv/w2775"),
                    )
                    .unwrap();
                    let w_t = remote_wiki_write_cmd(
                        &RemoteOs::Linux,
                        w2775,
                        Path::new("pages/etc/target.md"),
                        b"# Attack\\n".len(),
                        &pt.stamp,
                    )
                    .unwrap();
                    let mut wrapped = format!("PATH={fake_dir}:$PATH; export PATH; ").into_bytes();
                    wrapped.extend_from_slice(&w_t);
                    let o = exec_as(attacker_victim_user, wrapped, Some(b"# Attack\\n"));
                    assert_ne!(
                        o.status.code(),
                        Some(0),
                        "[{image}] {attacker_victim_user} with {fake_dir} must fail"
                    );
                }

                // (d) mkdir swaps `swaproot` to symlink to /srv/evil_dir -> no `nested` dir in /srv/evil_dir!
                exec_root("rm -rf /srv/w2775/swaproot /srv/evil_dir/nested /srv/evil_dir/t");
                let mk_cmd = remote_wiki_write_cmd(
                    &RemoteOs::Linux,
                    w2775,
                    Path::new("swaproot/nested/p.md"),
                    b"# Sub\n".len(),
                    &WikiStamp::MustNotExist,
                )
                .unwrap();
                let mut wrapped = b"PATH=/srv/fake_mkdir:$PATH; export PATH; ".to_vec();
                wrapped.extend_from_slice(&mk_cmd);
                let o = exec_as(attacker_victim_user, wrapped, Some(b"# Sub\n"));
                assert_ne!(
                    o.status.code(),
                    Some(0),
                    "[{image}] {attacker_victim_user} must refuse swapped subdir before nested mkdir"
                );
                let check_evil = exec_root(
                    "ls -A /srv/evil_dir && cat /srv/victim.txt && stat -c '%a %U:%G' /srv/victim.txt",
                );
                assert_eq!(
                    String::from_utf8_lossy(&check_evil.stdout).trim(),
                    "VICTIM_SECRET\n600 root:root",
                    "[{image}] evil_dir must stay empty (no t/nested) and victim.txt untouched for {attacker_victim_user}"
                );
            }
            eprintln!("Docker two-user test PASSED on {image} ({shell})!");
        }
    }

    #[cfg(unix)]
    #[test]
    fn remote_write_resists_deterministic_path_swap_attacks_and_read_change() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        let host_os = if cfg!(target_os = "macos") || cfg!(target_os = "freebsd") {
            RemoteOs::Bsd
        } else {
            RemoteOs::Linux
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let wiki = root.join("wiki");
        fs::create_dir_all(wiki.join("pages/etc")).unwrap();
        fs::set_permissions(&wiki, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(wiki.join("pages"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(wiki.join("pages/etc"), fs::Permissions::from_mode(0o700)).unwrap();

        let victim = root.join("victim.txt");
        fs::write(&victim, b"ORIGINAL_SECRET\n").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o600)).unwrap();
        let evil_dir = root.join("evil_dir");
        fs::create_dir(&evil_dir).unwrap();

        let old_path = std::env::var("PATH").unwrap_or_default();
        let run_with_fake = |bin_dir: &Path, script: Vec<u8>, stdin_bytes: Option<&[u8]>| {
            let new_path = format!("{}:{old_path}", bin_dir.display());
            let mut cmd = Command::new("sh");
            cmd.arg("-c")
                .arg(String::from_utf8(script).unwrap())
                .env("PATH", &new_path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            if stdin_bytes.is_some() {
                cmd.stdin(Stdio::piped());
            } else {
                cmd.stdin(Stdio::null());
            }
            let mut child = cmd.spawn().unwrap();
            if let Some(data) = stdin_bytes {
                child.stdin.take().unwrap().write_all(data).unwrap();
            }
            child.wait_with_output().unwrap()
        };

        // 1. Stand-in `mktemp -d`: swaps staging dir to a symlink to `evil_dir`
        let fake_mktemp = root.join("fake_mktemp");
        fs::create_dir(&fake_mktemp).unwrap();
        fs::write(
            fake_mktemp.join("mktemp"),
            format!(
                "#!/bin/sh\n\
                 p=$(/usr/bin/mktemp \"$@\") || exit $?\n\
                 rm -rf \"$p\" && ln -s '{}' \"$p\"\n\
                 printf '%s\\n' \"$p\"\n",
                evil_dir.display()
            ),
        )
        .unwrap();
        fs::set_permissions(
            fake_mktemp.join("mktemp"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/nginx.md"),
            b"ATTACKER\n".len(),
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        let out = run_with_fake(&fake_mktemp, cmd, Some(b"ATTACKER\n"));
        assert_eq!(out.status.code(), Some(EXIT_SYMLINK));
        assert!(fs::read_dir(&evil_dir).unwrap().next().is_none());

        // 2. Stand-in `cksum`: swaps `../target.md` to symlink to `evil_dir` (folder)
        //    and then to symlink to `victim.txt` (file) right before `mv`!
        let target_path = wiki.join("pages/etc/target.md");
        for (tag, link_target) in [("dir", &evil_dir), ("file", &victim)] {
            let _ = fs::remove_file(&target_path);
            fs::write(&target_path, b"# Base\n").unwrap();
            let r_cmd = remote_wiki_read_for_edit_cmd(
                &host_os,
                &remote_bytes(wiki.as_os_str()),
                Path::new("pages/etc/target.md"),
            )
            .unwrap();
            let ro = Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(r_cmd).unwrap())
                .output()
                .unwrap();
            let payload =
                parse_remote_read_for_edit(ro.status.code(), &ro.stdout, &ro.stderr, &wiki)
                    .unwrap();

            let fake_cksum = root.join(format!("fake_cksum_{tag}"));
            fs::create_dir(&fake_cksum).unwrap();
            fs::write(
                fake_cksum.join("cksum"),
                format!(
                    "#!/bin/sh\n\
                     out=$(/usr/bin/cksum \"$@\") || exit $?\n\
                     rm -f ../target.md && ln -s '{}' ../target.md\n\
                     printf '%s\\n' \"$out\"\n",
                    link_target.display()
                ),
            )
            .unwrap();
            fs::set_permissions(fake_cksum.join("cksum"), fs::Permissions::from_mode(0o755))
                .unwrap();
            let w_cmd = remote_wiki_write_cmd(
                &host_os,
                &remote_bytes(wiki.as_os_str()),
                Path::new("pages/etc/target.md"),
                b"# Payload\n".len(),
                &payload.stamp,
            )
            .unwrap();
            let out = run_with_fake(&fake_cksum, w_cmd, Some(b"# Payload\n"));
            assert_ne!(out.status.code(), Some(0), "cksum swap to {tag} must fail");
            assert!(
                fs::read_dir(&evil_dir).unwrap().next().is_none(),
                "no file `t` may appear inside evil_dir"
            );
            assert_eq!(fs::read(&victim).unwrap(), b"ORIGINAL_SECRET\n");
            assert_eq!(
                fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        // 3. Stand-in `mkdir`: swaps `swapsub` to symlink to `evil_dir` -> per-loop pwd -P catches it!
        let fake_mkdir = root.join("fake_mkdir");
        fs::create_dir(&fake_mkdir).unwrap();
        fs::write(
            fake_mkdir.join("mkdir"),
            format!(
                "#!/bin/sh\n\
                 /bin/mkdir \"$@\" || exit $?\n\
                 if [ -d ./swapsub ]; then rm -rf ./swapsub && ln -s '{}' ./swapsub; fi\n",
                evil_dir.display()
            ),
        )
        .unwrap();
        fs::set_permissions(fake_mkdir.join("mkdir"), fs::Permissions::from_mode(0o755)).unwrap();
        let mk_cmd = remote_wiki_write_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("swapsub/nested/p.md"),
            b"# Sub\n".len(),
            &WikiStamp::MustNotExist,
        )
        .unwrap();
        let out = run_with_fake(&fake_mkdir, mk_cmd, Some(b"# Sub\n"));
        assert_eq!(out.status.code(), Some(EXIT_SYMLINK));
        assert!(
            fs::read_dir(&evil_dir).unwrap().next().is_none(),
            "nested folder must NOT be created inside evil_dir"
        );

        // 4. Stand-in `cat` during `remote_wiki_read_for_edit_cmd`: modifies the
        //    page while it is being read -> post-cat stamp check returns EXIT_CHANGED!
        let _ = fs::remove_file(&target_path);
        fs::write(&target_path, b"# BeforeRead\n").unwrap();
        let fake_cat = root.join("fake_cat");
        fs::create_dir(&fake_cat).unwrap();
        fs::write(
            fake_cat.join("cat"),
            "#!/bin/sh\n\
             /bin/cat \"$@\" || exit $?\n\
             printf '# ModifiedDuringRead\\n' > ./target.md\n",
        )
        .unwrap();
        fs::set_permissions(fake_cat.join("cat"), fs::Permissions::from_mode(0o755)).unwrap();
        let r_cmd = remote_wiki_read_for_edit_cmd(
            &host_os,
            &remote_bytes(wiki.as_os_str()),
            Path::new("pages/etc/target.md"),
        )
        .unwrap();
        let out = run_with_fake(&fake_cat, r_cmd, None);
        assert_eq!(
            out.status.code(),
            Some(EXIT_CHANGED),
            "modifying page during read-for-edit cat must return EXIT_CHANGED"
        );
    }

    /// The last moment there is: every check has passed and `mv` or `ln` is
    /// being started. Only their own flags are left to keep the page here.
    #[cfg(unix)]
    #[test]
    fn a_page_that_becomes_a_link_as_it_is_moved_takes_nothing_outside() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        let os = match cfg!(target_os = "linux") {
            true => RemoteOs::Linux,
            false => RemoteOs::Bsd,
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let wiki = root.join("wiki");
        let (outside, bin) = (root.join("outside"), root.join("bin"));
        for dir in [&wiki, &outside, &bin] {
            fs::create_dir(dir).unwrap();
        }
        for tool in ["mv", "ln"] {
            crate::testutil::write_script(
                &bin.join(tool),
                &format!(
                    "#!/bin/sh\n\
                     for last; do :; done\n\
                     if [ \"$last\" = ../page.md ]; then\n\
                       rm -f ../page.md; /bin/ln -s '{}' ../page.md; : > '{}'\n\
                     fi\n\
                     exec /bin/{tool} \"$@\"\n",
                    outside.display(),
                    root.join(tool).display()
                ),
            );
        }
        let path = std::env::var("PATH").unwrap_or_default();
        let run = |script: Vec<u8>, path: &str, text: &[u8]| {
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(script).unwrap())
                .env("PATH", path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(text).unwrap();
            child.wait_with_output().unwrap()
        };
        let swapped = format!("{}:{path}", bin.display());
        let dir = remote_bytes(wiki.as_os_str());
        let rel = Path::new("page.md");
        let write = |stamp: &WikiStamp| remote_wiki_write_cmd(&os, &dir, rel, 5, stamp).unwrap();
        let nothing_outside = || fs::read_dir(&outside).unwrap().next().is_none();

        // a new page: the link is in its place, and is left alone
        let out = run(write(&WikiStamp::MustNotExist), &swapped, b"text\n");
        assert!(root.join("ln").exists(), "{out:?}");
        assert!(nothing_outside());
        assert_eq!(out.status.code(), Some(EXIT_EXISTS), "{out:?}");

        // a page that is there: the link itself is replaced
        let page = wiki.join("page.md");
        fs::remove_file(&page).unwrap();
        fs::write(&page, "old\n").unwrap();
        let read = remote_wiki_read_for_edit_cmd(&os, &dir, rel).unwrap();
        let read = run(read, &path, b"");
        let (code, text, why) = (read.status.code(), &read.stdout, &read.stderr);
        let old = parse_remote_read_for_edit(code, text, why, &wiki).unwrap();
        let out = run(write(&old.stamp), &swapped, b"text\n");
        assert!(root.join("mv").exists(), "{out:?}");
        assert!(nothing_outside());
        assert_eq!(out.status.code(), Some(0), "{out:?}");
        assert!(fs::symlink_metadata(&page).unwrap().is_file());
        assert_eq!(fs::read(&page).unwrap(), b"text\n");
    }
}
