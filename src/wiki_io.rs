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
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::cloud::{Asks, Refused, open_here};
use crate::dircmp::NameRule;
use crate::i18n::t;
use crate::platform::remote_bytes;
use crate::remote::sh_quote;
use crate::session::RemoteSession;
use crate::wiki::{
    MAX_SCAN_DEPTH, MAX_WIKI_BYTES, MAX_WIKI_PAGES, WikiDoc, WikiIndex, rel_to_folder,
};

/// Cap on raw stdout bytes accepted from a remote TOC `find` (`2 MiB`).
const REMOTE_SCAN_MAX_BYTES: usize = 2 * 1024 * 1024;
/// Short timeout for remote wiki TOC scans and page reads (never holds slots
/// for `TRANSFER_TIMEOUT = 6h`).
pub const WIKI_REMOTE_TIMEOUT: Duration = Duration::from_secs(15);
const EXIT_NOT_DIR: i32 = 21;
const EXIT_DENIED: i32 = 22;
const EXIT_FILE_MISSING: i32 = 23;
const EXIT_BROKEN_LINK: i32 = 24;
const EXIT_NOT_REGULAR: i32 = 25;
const EXIT_SYMLINK: i32 = 26;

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
    let mut script = Vec::with_capacity(quoted.len() + 360);
    script.extend_from_slice(b"LC_ALL=C; d=");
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
    let mut script = Vec::with_capacity(quoted_dir.len() + rel_str.len() * 2 + 320);
    script.extend_from_slice(b"LC_ALL=C; d=");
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
    let cmd = remote_scan_cmd(&remote_bytes(wiki_dir.as_os_str()));
    match session.exec_cancellable_within_quiet(&cmd, WIKI_REMOTE_TIMEOUT, cancel) {
        Ok(out) => parse_remote_scan(out.code, &out.stdout, &out.stderr),
        Err(e) => ScanOutcome::Denied(crate::dialog::clean(&e.message())),
    }
}

/// Decode raw file bytes (capped at `MAX_WIKI_BYTES + 1`) into a [`ReadOutcome`].
pub fn decode_doc_bytes(bytes: &[u8]) -> ReadOutcome {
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
    let text = String::from_utf8_lossy(slice);
    ReadOutcome::Doc(Arc::new(WikiDoc::parse(&text, truncated)))
}

/// Read one wiki page from a remote server over `session`.
pub fn read_remote(
    session: &RemoteSession,
    wiki_dir: &Path,
    rel_file: &Path,
    cancel: &AtomicBool,
) -> ReadOutcome {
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
            "LC_ALL=C; d='/var/lib/hdir/wiki'; cd -P -- \"$d\" || exit {EXIT_DENIED}\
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
}
