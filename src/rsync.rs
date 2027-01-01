//! Optional `rsync` transport for remote transfers (HDIR-192):
//! incremental sync (`-rlptv[z] --partial --progress`), exclude patterns,
//! `.gitignore` filtering, progress parsing, Esc cancellation (with process
//! group kill on Unix), and automatic fallback to the built-in tar/scp
//! transfer when `rsync` is unavailable or unsupported.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use crate::platform::{os_bytes, remote_bytes};
use crate::remote::{SshTarget, sh_quote};

/// `[rsync]` configuration section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RsyncConfig {
    /// Prefer `rsync` for local <-> remote copy transfers (default: false).
    pub enabled: bool,
    /// Pass `-z` for compression (default: true).
    pub compress: bool,
    /// Pass `--partial` so interrupted transfers can resume (default: true).
    pub partial: bool,
    /// Pass `--filter=:- .gitignore` (default: false).
    pub respect_gitignore: bool,
    /// Extra `--exclude=<pattern>` entries (e.g. `node_modules`, `.git`).
    pub exclude: Vec<String>,
}

impl Default for RsyncConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            compress: true,
            partial: true,
            respect_gitignore: false,
            exclude: Vec::new(),
        }
    }
}

/// Direction of a local <-> remote rsync transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Upload,
    Download,
}

/// Why a transfer fell back to the built-in tar/scp path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    Disabled,
    NotCopy,
    NotLocalRemote,
    UnsupportedPlatform,
    LocalMissing,
    RemoteMissing,
}

/// Decision between rsync and the built-in transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Rsync,
    Fallback(FallbackReason),
}

/// How remote path arguments are passed to `rsync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteArgsMode {
    /// Both client and server support `-s` (`--protect-args`, rsync >= 3.0.0):
    /// paths are sent over the protocol without remote shell parsing.
    /// Note: `-s` still allows rsync's own wildcard expansion on remote
    /// sources, so paths containing glob metacharacters fall back in both modes.
    ProtectArgs,
    /// Legacy mode (e.g. macOS openrsync / rsync 2.6.9): remote shell parses
    /// arguments so paths must be POSIX-quoted, and paths with glob
    /// metacharacters fall back to the built-in transfer.
    OldArgs {
        /// True when local rsync >= 3.2.4 (which defaults to secluded-args)
        /// talks to a < 3.0.0 server, requiring `--old-args`.
        pass_old_args_flag: bool,
    },
}

/// Error returned by [`build_argv`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// Unsupported edge case for rsync (e.g. non-UTF-8 path, glob char in
    /// OldArgs mode): caller should fall back to the built-in transfer.
    Fallback(String),
    /// Invalid configuration or arguments.
    Invalid(String),
}

/// Decide whether to use `rsync` or fall back to the built-in transfer.
pub fn decide_transport(
    cfg: &RsyncConfig,
    is_copy: bool,
    is_local_remote: bool,
    platform_supported: bool,
    local_has_rsync: bool,
    remote_has_rsync: bool,
) -> Transport {
    if !cfg.enabled {
        return Transport::Fallback(FallbackReason::Disabled);
    }
    if !is_copy {
        return Transport::Fallback(FallbackReason::NotCopy);
    }
    if !is_local_remote {
        return Transport::Fallback(FallbackReason::NotLocalRemote);
    }
    if !platform_supported {
        return Transport::Fallback(FallbackReason::UnsupportedPlatform);
    }
    if !local_has_rsync {
        return Transport::Fallback(FallbackReason::LocalMissing);
    }
    if !remote_has_rsync {
        return Transport::Fallback(FallbackReason::RemoteMissing);
    }
    Transport::Rsync
}

/// Remote shell probe for `rsync` availability and version in one round-trip.
pub fn remote_probe_cmd() -> &'static [u8] {
    b"rsync --version"
}

/// Parse `(major, minor, patch)` from `rsync --version` stdout.
/// Handles GNU rsync (`rsync  version 3.2.7  protocol version 31`) and
/// macOS openrsync (`rsync version 2.6.9 compatible`). Only inspects lines
/// starting with `rsync` or `openrsync` so SSH login banners cannot fool it.
pub fn parse_rsync_version(output: &str) -> Option<(u32, u32, u32)> {
    for line in output.lines() {
        let trimmed = line.trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if !lower.starts_with("rsync") && !lower.starts_with("openrsync") {
            continue;
        }
        let Some(idx) = lower.find("version ") else {
            continue;
        };
        // Skip "openrsync: protocol version 29" lines; look for rsync version.
        if lower[..idx].ends_with("protocol ") {
            continue;
        }
        let rest = trimmed[idx + "version ".len()..].trim_start();
        let token = rest.split_ascii_whitespace().next()?;
        let mut nums = token.split('.');
        let major: u32 = nums.next()?.parse().ok()?;
        let minor: u32 = nums.next()?.parse().ok()?;
        let patch: u32 = nums
            .next()
            .and_then(|p| {
                let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
                digits.parse().ok()
            })
            .unwrap_or(0);
        return Some((major, minor, patch));
    }
    None
}

/// Choose remote-argument mode based on local and remote `rsync --version`.
pub fn choose_args_mode(
    local_ver: Option<(u32, u32, u32)>,
    remote_ver: Option<(u32, u32, u32)>,
) -> RemoteArgsMode {
    if let (Some(l), Some(r)) = (local_ver, remote_ver)
        && l >= (3, 0, 0)
        && r >= (3, 0, 0)
    {
        return RemoteArgsMode::ProtectArgs;
    }
    let pass_old_args_flag = local_ver.is_some_and(|l| l >= (3, 2, 4));
    RemoteArgsMode::OldArgs { pass_old_args_flag }
}

/// Whether `path` contains glob or escape characters that remote rsync
/// interprets in legacy (non-`-s`) mode.
pub fn has_glob_meta(path: &Path) -> bool {
    let raw = remote_bytes(path.as_os_str());
    raw.iter()
        .any(|&b| matches!(b, b'*' | b'?' | b'[' | b']' | b'\\'))
}

/// Probe a local rsync binary with `--version`, returning `Some(parsed_ver)`
/// if it executed successfully (exit 0).
pub fn probe_local_version(program: &OsStr) -> Option<Option<(u32, u32, u32)>> {
    let out = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(parse_rsync_version(&text))
}

/// Build the `-e` SSH transport command reusing the session's ControlMaster
/// and port when configured.
///
/// Note: `rsync` splits `-e` on whitespace with its own quote parser (not
/// `/bin/sh`). Wrapping the whole `ControlPath=...` token in single quotes
/// (`'ControlPath=/path with space/sock'`) works on both GNU rsync and macOS
/// openrsync. Paths containing quotes, newlines, or non-UTF-8 bytes fall back
/// to the built-in transfer.
pub fn ssh_rsh_command(target: &SshTarget) -> Result<String, BuildError> {
    if target.host.is_empty()
        || target.host.starts_with('-')
        || target.host.chars().any(|c| c.is_control() || c == ':')
    {
        return Err(BuildError::Invalid(crate::tr!(
            "올바르지 않은 원격 호스트: {}",
            "Invalid remote host: {}",
            target.host
        )));
    }
    let mut parts: Vec<String> = vec![
        "ssh".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
    ];
    if let Some(port) = target.port {
        parts.push("-p".into());
        parts.push(port.to_string());
    }
    if !target.control_path.as_os_str().is_empty() {
        let cp = os_bytes(target.control_path.as_os_str());
        if cp.contains(&0) {
            return Err(BuildError::Fallback(
                crate::i18n::t(
                    "제어 소켓 경로에 NUL 문자가 있음",
                    "ControlPath contains NUL",
                )
                .to_string(),
            ));
        }
        let cp_str = std::str::from_utf8(&cp).map_err(|_| {
            BuildError::Fallback(
                crate::i18n::t("UTF-8이 아닌 소켓 경로", "Non-UTF-8 ControlPath").to_string(),
            )
        })?;
        if cp_str
            .chars()
            .any(|c| c == '\'' || c == '"' || c == '\n' || c == '\r')
        {
            return Err(BuildError::Fallback(
                crate::i18n::t(
                    "따옴표/줄바꿈이 포함된 소켓 경로는 rsync -e에서 폴백",
                    "ControlPath with quotes/newlines falls back from rsync -e",
                )
                .to_string(),
            ));
        }
        parts.push("-o".into());
        // Use the session's master, never become one: other sessions would
        // share it, and it would end with this transfer.
        parts.push("ControlMaster=no".into());
        parts.push("-o".into());
        parts.push(format!("'ControlPath={cp_str}'"));
    }
    Ok(parts.join(" "))
}

/// Format a remote `host:<path>` operand for rsync according to `mode`.
pub fn remote_operand(
    host: &str,
    path: &Path,
    trailing_slash: bool,
    mode: RemoteArgsMode,
) -> Result<OsString, BuildError> {
    if host.is_empty() || host.starts_with('-') || host.chars().any(|c| c.is_control() || c == ':')
    {
        return Err(BuildError::Invalid(crate::tr!(
            "올바르지 않은 원격 호스트: {host}",
            "Invalid remote host: {host}"
        )));
    }
    let mut raw = remote_bytes(path.as_os_str()).into_owned();
    if raw.is_empty() || raw.contains(&0) {
        return Err(BuildError::Invalid(
            crate::i18n::t("올바르지 않은 원격 경로", "Invalid remote path").to_string(),
        ));
    }
    if trailing_slash && !raw.ends_with(b"/") {
        raw.push(b'/');
    }
    // Even with `-s` (--protect-args), rsync still expands wildcards on remote
    // source paths on the server side, so fall back whenever glob metacharacters
    // appear in a remote operand.
    if has_glob_meta(path) {
        return Err(BuildError::Fallback(
            crate::i18n::t(
                "glob 문자가 든 원격 경로는 내장 전송으로 폴백",
                "Remote paths containing glob characters fall back to built-in transfer",
            )
            .to_string(),
        ));
    }
    match mode {
        RemoteArgsMode::ProtectArgs => {
            let s = std::str::from_utf8(&raw).map_err(|_| {
                BuildError::Fallback(
                    crate::i18n::t("UTF-8이 아닌 원격 경로", "Non-UTF-8 remote path").to_string(),
                )
            })?;
            Ok(OsString::from(format!("{host}:{s}")))
        }
        RemoteArgsMode::OldArgs { .. } => {
            // the old way hands the path to the login shell: POSIX quoting
            // holds for fish and csh only without these
            if raw.iter().any(|c| b"\\!\n".contains(c)) {
                return Err(BuildError::Fallback(
                    crate::i18n::t(
                        "\\, !, 줄바꿈이 든 원격 경로는 내장 전송으로 폴백",
                        "Remote paths holding \\, ! or a newline fall back to built-in transfer",
                    )
                    .to_string(),
                ));
            }
            let quoted = String::from_utf8(sh_quote(&raw)).map_err(|_| {
                BuildError::Fallback(
                    crate::i18n::t("UTF-8이 아닌 원격 경로", "Non-UTF-8 remote path").to_string(),
                )
            })?;
            Ok(OsString::from(format!("{host}:{quoted}")))
        }
    }
}

/// Build the full `rsync` argument vector (excluding the `"rsync"` program name).
pub fn build_argv(
    dir: Direction,
    target: &SshTarget,
    sources: &[PathBuf],
    dest_dir: &Path,
    cfg: &RsyncConfig,
    mode: RemoteArgsMode,
) -> Result<Vec<OsString>, BuildError> {
    if sources.is_empty() {
        return Err(BuildError::Invalid(
            crate::i18n::t("전송할 항목이 없음", "No items to transfer").to_string(),
        ));
    }
    let mut args: Vec<OsString> = Vec::new();
    // Use -rlptv[z] (recursive, symlinks, perms, times, verbose) instead of -a
    // to avoid -goD (owner/group/device/specials) which mismatch built-in
    // transfer behavior and fail for non-root users.
    let mut short = String::from("-rlptv");
    if cfg.compress {
        short.push('z');
    }
    args.push(OsString::from(short));
    match mode {
        RemoteArgsMode::ProtectArgs => args.push(OsString::from("-s")),
        RemoteArgsMode::OldArgs {
            pass_old_args_flag: true,
        } => args.push(OsString::from("--old-args")),
        RemoteArgsMode::OldArgs {
            pass_old_args_flag: false,
        } => {}
    }
    if cfg.partial {
        args.push(OsString::from("--partial"));
    }
    args.push(OsString::from("--progress"));
    if cfg.respect_gitignore {
        args.push(OsString::from("--filter=:- .gitignore"));
    }
    for pat in &cfg.exclude {
        if pat.is_empty() || pat.contains('\0') || pat.contains('\n') || pat.contains('\r') {
            return Err(BuildError::Invalid(crate::tr!(
                "잘못된 제외 패턴: {pat:?}",
                "Invalid exclude pattern: {pat:?}"
            )));
        }
        args.push(OsString::from(format!("--exclude={pat}")));
    }
    args.push(OsString::from("-e"));
    args.push(OsString::from(ssh_rsh_command(target)?));
    args.push(OsString::from("--"));

    match dir {
        Direction::Upload => {
            for src in sources {
                args.push(src.as_os_str().to_owned());
            }
            args.push(remote_operand(&target.host, dest_dir, true, mode)?);
        }
        Direction::Download => {
            for src in sources {
                args.push(remote_operand(&target.host, src, false, mode)?);
            }
            let mut dst = dest_dir.as_os_str().to_owned();
            let s = dst.to_string_lossy();
            if !s.ends_with('/') && !s.ends_with('\\') {
                dst.push(std::path::MAIN_SEPARATOR_STR);
            }
            args.push(dst);
        }
    }
    Ok(args)
}

/// Parsed rsync `--progress` update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    pub bytes: u64,
    pub percent: u8,
    pub rate: String,
    pub eta: String,
}

/// Event streamed from `rsync -v --progress` stdout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RsyncEvent {
    Item(String),
    Progress(Progress),
    /// Any other line: a header, a summary, a name that is not UTF-8.
    Other,
    /// A line as it came ([`run_program_lines`]).
    Line(Vec<u8>),
}

/// Parse one line/segment of `rsync --progress` output such as
/// `  1,234,567  45%   12.34MB/s    0:00:05` or `1024 100% 1.00MB/s 0:00:00 (xfr#1, to-chk=0/1)`.
pub fn parse_progress_line(line: &str) -> Option<Progress> {
    let tokens: Vec<&str> = line.split_ascii_whitespace().collect();
    if tokens.len() < 4 {
        return None;
    }
    let bytes_clean: String = tokens[0].chars().filter(|&c| c != ',').collect();
    if bytes_clean.is_empty() || !bytes_clean.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let bytes: u64 = bytes_clean.parse().ok()?;
    let pct_str = tokens[1].strip_suffix('%')?;
    let percent: u8 = pct_str.parse().ok()?;
    if percent > 100 {
        return None;
    }
    let rate = tokens[2];
    if !rate.contains("/s") {
        return None;
    }
    let eta = tokens[3];
    Some(Progress {
        bytes,
        percent,
        rate: rate.to_string(),
        eta: eta.to_string(),
    })
}

/// Decode rsync's `\#ooo` octal byte escapes (emitted in `-v` output for
/// non-ASCII bytes when `-8` is not active) back into UTF-8.
pub fn unescape_rsync_name(s: &str) -> String {
    String::from_utf8_lossy(&unescape_rsync_bytes(s.as_bytes())).into_owned()
}

/// rsync's `\#ooo` escapes decoded on raw output bytes. openrsync escapes
/// only some bytes of a UTF-8 character (the lead byte stays raw), so a line
/// is valid UTF-8 only after this.
pub fn unescape_rsync_bytes(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 4 < bytes.len()
            && bytes[i] == b'\\'
            && bytes[i + 1] == b'#'
            && (b'0'..=b'3').contains(&bytes[i + 2])
            && (b'0'..=b'7').contains(&bytes[i + 3])
            && (b'0'..=b'7').contains(&bytes[i + 4])
        {
            out.push(
                ((bytes[i + 2] - b'0') << 6) | ((bytes[i + 3] - b'0') << 3) | (bytes[i + 4] - b'0'),
            );
            i += 5;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// One output line of `rsync -v --progress`, as raw bytes, to an event.
pub fn classify_line(raw: &[u8]) -> Option<RsyncEvent> {
    let dec = unescape_rsync_bytes(raw);
    let s = std::str::from_utf8(&dec).ok()?;
    if let Some(p) = parse_progress_line(s) {
        return Some(RsyncEvent::Progress(p));
    }
    item_text(s).map(RsyncEvent::Item)
}

/// Parse a transferred item path line from `rsync -v --progress` stdout,
/// ignoring status headers, summaries, and progress lines, and decoding
/// rsync's `\#ooo` octal escapes for non-ASCII filenames.
pub fn parse_item_line(line: &str) -> Option<String> {
    item_text(line).map(|t| unescape_rsync_name(&t))
}

/// An item line already unescaped, or None for headers and summaries.
fn item_text(line: &str) -> Option<String> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    // (a name may start with a space; a blank line is no name)
    if trimmed.trim().is_empty() || parse_progress_line(trimmed).is_some() {
        return None;
    }
    const IGNORED_PREFIXES: &[&str] = &[
        "sending incremental file list",
        "receiving incremental file list",
        "building file list",
        "created directory ",
        "total size is ",
        "rsync:",
        "rsync error:",
    ];
    if IGNORED_PREFIXES.iter().any(|p| trimmed.starts_with(p))
        || (trimmed.starts_with("sent ") && trimmed.contains(" bytes  received "))
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Outcome of executing an rsync process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Done {
        last_bytes: u64,
    },
    /// Exit code 24: some source files vanished before transfer (warning).
    Vanished {
        last_bytes: u64,
        message: String,
    },
    /// Exit code 23: partial transfer due to error (some files may have landed).
    Partial {
        last_bytes: u64,
        message: String,
    },
    Cancelled,
    /// Any other end; `code` is None when rsync did not run or was killed.
    Failed {
        code: Option<i32>,
        message: String,
    },
}

/// Run `program` (`"rsync"` in production) with `args`, streaming `--progress`
/// updates to `on_progress` and killing the child (and its process group on
/// Unix) immediately when `cancel` is set.
pub fn run_program(
    program: impl AsRef<OsStr>,
    args: &[OsString],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> RunOutcome {
    run_program_polling(program, args, |ev| {
        if let Some(RsyncEvent::Progress(p)) = ev {
            on_progress(p);
        }
        cancel.load(Ordering::Relaxed)
    })
}

/// How long the rest of rsync has to tidy up once rsync itself has ended after
/// a cancel. (Longer in tests: they run on busy machines.)
#[cfg(unix)]
const TIDY_UP: Duration = Duration::from_millis(if cfg!(test) { 2000 } else { 300 });

/// Whether the child `pid` has ended; it is left to be waited for. An error
/// counts as ended: there is nothing to wait for then.
#[cfg(unix)]
fn has_ended(pid: libc::pid_t) -> bool {
    // SAFETY: `info` is a plain C struct that waitid fills in; all zero is a
    // valid value, and what it holds when no child has ended.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let how = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, how) != 0 || info.si_pid() != 0
    }
}

/// Terminate `child` (and its process group on Unix). When `graceful` is true,
/// send `SIGTERM` first and wait briefly so rsync can clean up temporary files
/// before falling back to `SIGKILL`.
fn terminate_child(child: &mut std::process::Child, graceful: bool) {
    #[cfg(unix)]
    {
        let pgid = child.id() as libc::pid_t;
        if pgid > 0 {
            if graceful {
                // SAFETY: child was spawned with process_group(0), so its pid is
                // the process group leader; SIGTERM lets rsync clean up temp files.
                unsafe {
                    libc::kill(-pgid, libc::SIGTERM);
                }
                for _ in 0..32 {
                    if has_ended(pgid) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                // The receiving half of rsync tidies its temporary file up at
                // the same time, and is not seen from here.
                std::thread::sleep(TIDY_UP);
            }
            // Also when rsync itself has ended: a helper it started may not
            // have. It is not reaped yet, so its id cannot be another's.
            // SAFETY: pgid is the child's own process group created via process_group(0).
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = graceful;
    let _ = child.kill();
    let _ = child.wait();
}

/// Longest output line kept: a path of 4096 bytes takes five times that when
/// every byte is escaped.
const MAX_LINE: usize = 32 * 1024;
/// How much of the error output is kept (its first line is shown).
const MAX_ERR: usize = 64 * 1024;
/// Once rsync has ended, its output is taken as complete after this long
/// without more of it, and after [`DRAIN_MAX`] in any case. Something it
/// started (ssh staying as a connection master) can hold the pipes for good.
const DRAIN_QUIET: Duration = Duration::from_secs(2);
const DRAIN_MAX: Duration = Duration::from_secs(10);

/// Like [`run_program`], driven by a single callback `poll(Option<RsyncEvent>) -> bool`
/// (returns `true` when cancelled) so callers holding a `&mut TransferCtl` need no
/// aliasing or `unsafe`.
pub fn run_program_polling(
    program: impl AsRef<OsStr>,
    args: &[OsString],
    poll: impl FnMut(Option<RsyncEvent>) -> bool,
) -> RunOutcome {
    let classify = |line: &[u8]| classify_line(line).unwrap_or(RsyncEvent::Other);
    run_program_reading(program.as_ref(), args, classify, poll)
}

/// The same with an output of another form (`--out-format`): `poll` is given
/// every line that is not empty. `true`: end it.
pub fn run_program_lines(
    program: &OsStr,
    args: &[OsString],
    mut poll: impl FnMut(Option<&[u8]>) -> bool,
) -> RunOutcome {
    let as_it_is = |line: &[u8]| RsyncEvent::Line(line.to_vec());
    run_program_reading(program, args, as_it_is, |ev| match ev {
        Some(RsyncEvent::Line(line)) => poll(Some(&line)),
        _ => poll(None),
    })
}

fn run_program_reading(
    program: &OsStr,
    args: &[OsString],
    classify: impl Fn(&[u8]) -> RsyncEvent + Send + 'static,
    mut poll: impl FnMut(Option<RsyncEvent>) -> bool,
) -> RunOutcome {
    if poll(None) {
        return RunOutcome::Cancelled;
    }
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return RunOutcome::Failed {
                code: None,
                message: format!("{}: {e}", program.to_string_lossy()),
            };
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, rx) = std::sync::mpsc::channel::<RsyncEvent>();
    std::thread::spawn(move || {
        let Some(mut out) = stdout else { return };
        let mut buf = [0u8; 4096];
        let mut cur = Vec::new();
        let emit = |buf: &[u8], tx: &std::sync::mpsc::Sender<RsyncEvent>| {
            if !buf.is_empty() {
                let _ = tx.send(classify(buf));
            }
        };
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b == b'\r' || b == b'\n' {
                    emit(&cur, &tx);
                    cur.clear();
                } else if cur.len() < MAX_LINE {
                    cur.push(b);
                }
            }
        }
        emit(&cur, &tx);
    });
    let err_text = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let err_buf = std::sync::Arc::clone(&err_text);
    // (nothing is sent: the channel closes when the reader ends)
    let (err_tx, err_ended) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let _err_tx = err_tx;
        let Some(mut e) = stderr else { return };
        let mut buf = [0u8; 4096];
        while let Ok(n) = e.read(&mut buf) {
            if n == 0 {
                break;
            }
            if let Ok(mut all) = err_buf.lock() {
                let room = MAX_ERR.saturating_sub(all.len());
                all.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    });

    let mut last_bytes = 0u64;
    let status = loop {
        let mut cancelled = false;
        while let Ok(ev) = rx.try_recv() {
            if let RsyncEvent::Progress(ref p) = ev {
                last_bytes = p.bytes;
            }
            cancelled |= poll(Some(ev));
        }
        if cancelled || poll(None) {
            terminate_child(&mut child, true);
            return RunOutcome::Cancelled;
        }
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => {
                terminate_child(&mut child, false);
                return RunOutcome::Failed {
                    code: None,
                    message: format!("{}: {e}", program.to_string_lossy()),
                };
            }
        }
    };
    // The readers are not joined: see [`DRAIN_QUIET`]. A cancel ends the wait.
    let step = Duration::from_millis(50);
    let end = std::time::Instant::now() + DRAIN_MAX;
    let mut quiet = std::time::Instant::now() + DRAIN_QUIET;
    let waiting = |quiet| std::time::Instant::now() < end.min(quiet);
    let mut cancelled = false;
    while !cancelled && waiting(quiet) {
        match rx.recv_timeout(step) {
            Ok(ev) => {
                if let RsyncEvent::Progress(ref p) = ev {
                    last_bytes = p.bytes;
                }
                cancelled = poll(Some(ev));
                quiet = std::time::Instant::now() + DRAIN_QUIET;
            }
            Err(RecvTimeoutError::Timeout) => cancelled = poll(None),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    let quiet = std::time::Instant::now() + DRAIN_QUIET;
    while !cancelled && waiting(quiet) {
        match err_ended.recv_timeout(step) {
            Err(RecvTimeoutError::Timeout) => cancelled = poll(None),
            _ => break,
        }
    }
    let stderr_bytes = err_text.lock().map(|b| b.clone()).unwrap_or_default();
    match status {
        st if st.success() => RunOutcome::Done { last_bytes },
        st if st.code() == Some(24) => {
            let msg = crate::session::first_line(
                &stderr_bytes,
                crate::i18n::t(
                    "전송 중 일부 원본 파일이 사라짐 (rsync 24)",
                    "Some source files vanished during transfer (rsync 24)",
                ),
            );
            RunOutcome::Vanished {
                last_bytes,
                message: msg,
            }
        }
        st if st.code() == Some(23) => {
            let msg = crate::session::first_line(
                &stderr_bytes,
                crate::i18n::t(
                    "일부 항목만 전송됨 (rsync 23)",
                    "Partial transfer due to error (rsync 23)",
                ),
            );
            RunOutcome::Partial {
                last_bytes,
                message: msg,
            }
        }
        st => {
            let msg = crate::session::first_line(
                &stderr_bytes,
                &crate::tr!(
                    "rsync 종료 코드 {}",
                    "rsync exit code {}",
                    st.code().unwrap_or(-1)
                ),
            );
            RunOutcome::Failed {
                code: st.code(),
                message: msg,
            }
        }
    }
}

/// The exit code of ssh, which rsync passes on, when the connection failed.
pub const SSH_FAILED: i32 = 255;

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> SshTarget {
        SshTarget {
            host: "web".into(),
            port: Some(2222),
            control_path: PathBuf::from("/tmp/hdir cm/sock"),
        }
    }

    /// rsync's ssh must not take up a `ControlPath` of the ssh config either.
    #[test]
    fn a_target_without_sharing_turns_it_off_in_the_ssh_of_rsync() {
        let argv = build_argv(
            Direction::Upload,
            &target().without_sharing(),
            &[PathBuf::from("/src/a b")],
            Path::new("/srv"),
            &RsyncConfig::default(),
            RemoteArgsMode::ProtectArgs,
        )
        .unwrap();
        let e = argv.iter().position(|a| a == "-e").unwrap();
        let ssh = argv[e + 1].to_string_lossy();
        assert!(ssh.contains("'ControlPath=none'"), "{ssh}");
    }

    #[test]
    fn transport_decision_falls_back_when_disabled_move_platform_or_missing() {
        let off = RsyncConfig::default();
        assert_eq!(
            decide_transport(&off, true, true, true, true, true),
            Transport::Fallback(FallbackReason::Disabled)
        );
        let on = RsyncConfig {
            enabled: true,
            ..RsyncConfig::default()
        };
        assert_eq!(
            decide_transport(&on, true, true, true, true, true),
            Transport::Rsync
        );
        assert_eq!(
            decide_transport(&on, false, true, true, true, true),
            Transport::Fallback(FallbackReason::NotCopy)
        );
        assert_eq!(
            decide_transport(&on, true, false, true, true, true),
            Transport::Fallback(FallbackReason::NotLocalRemote)
        );
        assert_eq!(
            decide_transport(&on, true, true, false, true, true),
            Transport::Fallback(FallbackReason::UnsupportedPlatform)
        );
        assert_eq!(
            decide_transport(&on, true, true, true, false, true),
            Transport::Fallback(FallbackReason::LocalMissing)
        );
        assert_eq!(
            decide_transport(&on, true, true, true, true, false),
            Transport::Fallback(FallbackReason::RemoteMissing)
        );
    }

    #[test]
    fn parse_version_and_choose_args_mode() {
        let gnu_new = "rsync  version 3.2.7  protocol version 31\nCopyright ...";
        let gnu_old = "rsync  version 3.2.3  protocol version 31\n";
        let openrsync = "openrsync: protocol version 29\nrsync version 2.6.9 compatible\n";
        assert_eq!(parse_rsync_version(gnu_new), Some((3, 2, 7)));
        assert_eq!(parse_rsync_version(gnu_old), Some((3, 2, 3)));
        assert_eq!(parse_rsync_version(openrsync), Some((2, 6, 9)));
        assert_eq!(
            parse_rsync_version(
                "Welcome! Server version 9.9.9\nrsync  version 3.2.7  protocol version 31"
            ),
            Some((3, 2, 7))
        );
        assert_eq!(parse_rsync_version("Welcome! Server version 9.9.9\n"), None);
        assert_eq!(parse_rsync_version("nonsense"), None);

        assert_eq!(
            choose_args_mode(Some((3, 2, 7)), Some((3, 2, 3))),
            RemoteArgsMode::ProtectArgs
        );
        assert_eq!(
            choose_args_mode(Some((2, 6, 9)), Some((3, 2, 7))),
            RemoteArgsMode::OldArgs {
                pass_old_args_flag: false
            }
        );
        assert_eq!(
            choose_args_mode(Some((3, 2, 7)), Some((2, 6, 9))),
            RemoteArgsMode::OldArgs {
                pass_old_args_flag: true
            }
        );
    }

    #[test]
    fn build_argv_protect_args_and_old_args_modes() {
        let cfg = RsyncConfig {
            enabled: true,
            compress: true,
            partial: true,
            respect_gitignore: true,
            exclude: vec!["node_modules".into(), ".git".into()],
        };
        // ProtectArgs: -s, unquoted remote path; glob metacharacters still fall back
        let up_s = build_argv(
            Direction::Upload,
            &target(),
            &[PathBuf::from("/local/a b.txt")],
            Path::new("/srv/it's dir"),
            &cfg,
            RemoteArgsMode::ProtectArgs,
        )
        .unwrap();
        let strs: Vec<String> = up_s
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(strs[0], "-rlptvz");
        assert!(strs.contains(&"-s".to_string()));
        assert!(strs.contains(&"--partial".to_string()));
        assert!(strs.contains(&"--progress".to_string()));
        assert!(strs.contains(&"--filter=:- .gitignore".to_string()));
        assert!(strs.contains(&"--exclude=node_modules".to_string()));
        assert!(strs.contains(&"--exclude=.git".to_string()));
        let e_idx = strs.iter().position(|s| s == "-e").unwrap();
        assert!(strs[e_idx + 1].contains("-p 2222"));
        assert!(strs[e_idx + 1].contains("'ControlPath=/tmp/hdir cm/sock'"));
        assert_eq!(strs.last().unwrap(), "web:/srv/it's dir/");

        let down_s = build_argv(
            Direction::Download,
            &target(),
            &[PathBuf::from("/srv/한 글/a'b.log")],
            Path::new("/tmp/dst"),
            &cfg,
            RemoteArgsMode::ProtectArgs,
        )
        .unwrap();
        let dstrs: Vec<String> = down_s
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(dstrs.contains(&"web:/srv/한 글/a'b.log".to_string()));

        // Glob metacharacters fall back in ProtectArgs as well as OldArgs
        let glob_protect = build_argv(
            Direction::Download,
            &target(),
            &[PathBuf::from("/srv/report[1].txt")],
            Path::new("/tmp/dst"),
            &cfg,
            RemoteArgsMode::ProtectArgs,
        )
        .unwrap_err();
        assert!(matches!(glob_protect, BuildError::Fallback(_)));

        // OldArgs: POSIX sh_quote, --old-args when requested, glob chars fall back
        let up_old = build_argv(
            Direction::Upload,
            &target(),
            &[PathBuf::from("/local/a b.txt")],
            Path::new("/srv/it's dir"),
            &cfg,
            RemoteArgsMode::OldArgs {
                pass_old_args_flag: true,
            },
        )
        .unwrap();
        let ostrs: Vec<String> = up_old
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(ostrs.contains(&"--old-args".to_string()));
        assert_eq!(ostrs.last().unwrap(), "web:'/srv/it'\\''s dir/'");

        let glob_err = build_argv(
            Direction::Download,
            &target(),
            &[PathBuf::from("/srv/report[1].txt")],
            Path::new("/tmp/dst"),
            &cfg,
            RemoteArgsMode::OldArgs {
                pass_old_args_flag: false,
            },
        )
        .unwrap_err();
        assert!(matches!(glob_err, BuildError::Fallback(_)));

        // Bad exclude pattern with newline is rejected as Invalid
        let bad = RsyncConfig {
            enabled: true,
            exclude: vec!["foo\nbar".into()],
            ..RsyncConfig::default()
        };
        assert!(matches!(
            build_argv(
                Direction::Upload,
                &target(),
                &[PathBuf::from("/a")],
                Path::new("/b"),
                &bad,
                RemoteArgsMode::ProtectArgs,
            ),
            Err(BuildError::Invalid(_))
        ));
    }

    #[test]
    fn parse_progress_and_item_lines() {
        let p = parse_progress_line("  1,234,567  45%   12.34MB/s    0:00:05").unwrap();
        assert_eq!(p.bytes, 1_234_567);
        assert_eq!(p.percent, 45);
        assert_eq!(p.rate, "12.34MB/s");
        assert_eq!(p.eta, "0:00:05");

        let p2 =
            parse_progress_line("        1024 100%    1.00MB/s    0:00:00 (xfr#1, to-chk=0/1)")
                .unwrap();
        assert_eq!(p2.bytes, 1024);
        assert_eq!(p2.percent, 100);

        assert!(parse_progress_line("sending incremental file list").is_none());
        assert!(parse_progress_line("foo.txt").is_none());
        assert!(parse_progress_line("100 105% 1MB/s 0:00:00").is_none());

        assert_eq!(parse_item_line("foo.txt").as_deref(), Some("foo.txt"));
        assert_eq!(
            parse_item_line("dir/sub.txt").as_deref(),
            Some("dir/sub.txt")
        );
        // Octal-escaped non-ASCII ("한글 파일.txt") emitted by rsync -v without -8
        assert_eq!(
            parse_item_line(r"\#355\#225\#234\#352\#270\#200 \#355\#214\#214\#354\#235\#274.txt")
                .as_deref(),
            Some("한글 파일.txt")
        );
        // openrsync keeps UTF-8 lead bytes raw and escapes only the
        // continuation bytes, so the line is not UTF-8 until it is unescaped
        let openrsync: &[u8] = b"\xed\\#225\\#234\xea\xb8\\#200 \xed\\#214\\#214\xec\\#235\xbc.txt";
        match classify_line(openrsync) {
            Some(RsyncEvent::Item(n)) => assert_eq!(n, "한글 파일.txt"),
            other => panic!("{other:?}"),
        }
        assert_eq!(parse_item_line("sending incremental file list"), None);
        assert_eq!(
            parse_item_line("sent 100 bytes  received 20 bytes  240.00 bytes/sec"),
            None
        );
        assert_eq!(
            parse_item_line("  1,234,567  45%   12.34MB/s    0:00:05"),
            None
        );
    }

    #[test]
    fn a_name_that_starts_with_a_space_is_an_item() {
        assert_eq!(parse_item_line(" a b.txt").as_deref(), Some(" a b.txt"));
        assert_eq!(parse_item_line("   "), None);
        assert_eq!(
            parse_item_line("          0   0%    0.00kB/s    0:00:00"),
            None
        );
    }

    #[cfg(unix)]
    fn sh(script: &str) -> (RunOutcome, Vec<String>, Duration) {
        let start = std::time::Instant::now();
        let mut items = Vec::new();
        let args = [OsString::from("-c"), OsString::from(script)];
        let out = run_program_polling("/bin/sh", &args, |ev| {
            if let Some(RsyncEvent::Item(i)) = ev {
                items.push(i);
            }
            false
        });
        (out, items, start.elapsed())
    }

    #[cfg(unix)]
    #[test]
    fn a_grandchild_holding_the_pipes_does_not_hold_up_a_finished_run() {
        let (out, items, took) = sh("sleep 40 & echo a.txt; echo 'no space' >&2; exit 23");
        let RunOutcome::Partial { message, .. } = out else {
            panic!("{out:?}");
        };
        assert_eq!(message, "no space");
        assert_eq!(items, ["a.txt"]);
        assert!(took < Duration::from_secs(30), "{took:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_very_long_escaped_name_is_kept_whole() {
        // 700 Hangul syllables take 10,500 bytes when every byte is escaped
        let (_, items, _) =
            sh(r"i=0; while [ $i -lt 700 ]; do printf '\#355\#225\#234'; i=$((i+1)); done; echo");
        assert_eq!(items, ["한".repeat(700)]);
    }

    /// `pid` is there and not a zombie (a container may have nobody to reap it).
    #[cfg(unix)]
    fn runs(pid: libc::pid_t) -> bool {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let zombie = stat.rsplit(')').next().is_some_and(|s| s.starts_with(" Z"));
        // SAFETY: kill(pid, 0) only checks whether the process exists.
        !zombie && unsafe { libc::kill(pid, 0) } == 0
    }

    #[cfg(unix)]
    #[test]
    fn a_cancel_leaves_the_receiving_half_time_to_tidy_up() {
        let tmp = tempfile::tempdir().unwrap();
        let (ready, tidy) = (tmp.path().join("ready"), tmp.path().join("tidy"));
        // the leader ends at once, its other half needs a moment
        let script = format!(
            "(trap 'sleep 0.1; echo > {}; exit' TERM; echo > {}; while :; do sleep 0.01; done) & wait",
            tidy.display(),
            ready.display()
        );
        let args = [OsString::from("-c"), OsString::from(script)];
        let out = run_program_polling("/bin/sh", &args, |_| ready.exists());
        assert_eq!(out, RunOutcome::Cancelled);
        assert!(tidy.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_cancel_ends_the_wait_for_output_held_open() {
        let start = std::time::Instant::now();
        let args = [
            OsString::from("-c"),
            OsString::from("sleep 40 & echo a.txt; exit 0"),
        ];
        let mut seen = None;
        let out = run_program_polling("/bin/sh", &args, |ev| {
            if ev.is_some() {
                seen = Some(std::time::Instant::now());
            }
            // well after the shell has ended, well before the wait would
            seen.is_some_and(|s| s.elapsed() > Duration::from_millis(500))
        });
        assert_eq!(out, RunOutcome::Done { last_bytes: 0 });
        let took = seen.unwrap().elapsed();
        assert!(took < DRAIN_QUIET, "{took:?} of {:?}", start.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_kills_a_helper_that_ignores_the_polite_signal() {
        let tmp = tempfile::tempdir().unwrap();
        let pidfile = tmp.path().join("pid");
        // the leader ends at SIGTERM, the helper does not
        let script = format!(
            "(trap '' TERM; echo ready > {0}.ready; exec sleep 40) & echo $! > {0}; wait",
            pidfile.display()
        );
        let ready = tmp.path().join("pid.ready");
        let args = [OsString::from("-c"), OsString::from(script)];
        let mut pid: libc::pid_t = 0;
        let out = run_program_polling("/bin/sh", &args, |_| {
            let text = std::fs::read_to_string(&pidfile).unwrap_or_default();
            pid = text.trim().parse().unwrap_or(0);
            pid > 0 && text.ends_with('\n') && ready.exists()
        });
        assert_eq!(out, RunOutcome::Cancelled);
        let start = std::time::Instant::now();
        while runs(pid) {
            assert!(start.elapsed() < Duration::from_secs(30), "still running");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn run_program_streams_progress_exit_codes_and_cancels_cleanly() {
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let args = vec![
            OsString::from("-c"),
            OsString::from(
                "printf 'a.txt\\n  512  50%%  1.00MB/s  0:00:01\\r  1024 100%%  2.00MB/s  0:00:00\\n'",
            ),
        ];
        let out = run_program("/bin/sh", &args, &cancel, |p| seen.push(p));
        assert_eq!(out, RunOutcome::Done { last_bytes: 1024 });
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].percent, 50);
        assert_eq!(seen[1].percent, 100);

        // Exit code 24 -> Vanished (warning)
        let out24 = run_program(
            "/bin/sh",
            &[
                OsString::from("-c"),
                OsString::from("echo 'file has vanished' >&2; exit 24"),
            ],
            &cancel,
            |_| {},
        );
        assert!(matches!(out24, RunOutcome::Vanished { .. }));

        // Exit code 23 -> Partial
        let out23 = run_program(
            "/bin/sh",
            &[
                OsString::from("-c"),
                OsString::from("echo 'some files failed' >&2; exit 23"),
            ],
            &cancel,
            |_| {},
        );
        assert!(matches!(out23, RunOutcome::Partial { .. }));

        // Cancel stops a long-running child with a backgrounded grandchild
        // inheriting stderr (reproducing dash / ssh-under-rsync) promptly and
        // kills the grandchild too.
        let tmp = tempfile::tempdir().unwrap();
        let pidfile = tmp.path().join("gc.pid");
        let c_bg = std::sync::Arc::new(AtomicBool::new(false));
        let c_trigger = std::sync::Arc::clone(&c_bg);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            c_trigger.store(true, Ordering::Relaxed);
        });
        let slow = vec![
            OsString::from("-c"),
            OsString::from(format!("sleep 30 & echo $! > {}; wait", pidfile.display())),
        ];
        let start = std::time::Instant::now();
        let out2 = run_program("/bin/sh", &slow, &c_bg, |_| {});
        assert_eq!(out2, RunOutcome::Cancelled);
        assert!(start.elapsed() < Duration::from_secs(15));
        if let Ok(pid_str) = std::fs::read_to_string(&pidfile)
            && let Ok(pid) = pid_str.trim().parse::<libc::pid_t>()
        {
            // it is there until init reaps it, which takes a while on a busy
            // machine; by itself it would live for 30 s
            // SAFETY: kill(pid, 0) only checks whether the process exists.
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(
                    start.elapsed() < Duration::from_secs(25),
                    "grandchild pid {pid} should have been terminated"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
