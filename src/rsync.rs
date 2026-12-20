//! Optional `rsync` transport for remote transfers (HDIR-192):
//! incremental sync (`-avz --partial --progress`), exclude patterns,
//! `.gitignore` filtering, progress parsing, Esc cancellation, and automatic
//! fallback to the built-in tar/scp transfer when `rsync` is unavailable on
//! either side.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::platform::{os_bytes, remote_bytes};
use crate::remote::{SshTarget, sh_quote, uses_master};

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
    LocalMissing,
    RemoteMissing,
}

/// Decision between rsync and the built-in transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Rsync,
    Fallback(FallbackReason),
}

/// Decide whether to use `rsync` or fall back to the built-in transfer.
pub fn decide_transport(
    cfg: &RsyncConfig,
    is_copy: bool,
    is_local_remote: bool,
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
    if !local_has_rsync {
        return Transport::Fallback(FallbackReason::LocalMissing);
    }
    if !remote_has_rsync {
        return Transport::Fallback(FallbackReason::RemoteMissing);
    }
    Transport::Rsync
}

/// Remote shell probe for `rsync` availability.
pub fn remote_probe_cmd() -> &'static [u8] {
    b"command -v rsync >/dev/null 2>&1"
}

/// Build the `-e` SSH transport command reusing the session's ControlMaster
/// and port when configured.
pub fn ssh_rsh_command(target: &SshTarget) -> Result<String, String> {
    if target.host.is_empty() || target.host.starts_with('-') {
        return Err(crate::tr!(
            "올바르지 않은 원격 호스트: {}",
            "Invalid remote host: {}",
            target.host
        ));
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
    if uses_master(target) {
        let cp = os_bytes(target.control_path.as_os_str());
        if cp.contains(&0) {
            return Err(crate::i18n::t(
                "제어 소켓 경로에 NUL 문자가 있음",
                "ControlPath contains NUL",
            )
            .to_string());
        }
        let quoted = String::from_utf8(sh_quote(&cp)).map_err(|_| {
            crate::i18n::t("UTF-8이 아닌 소켓 경로", "Non-UTF-8 ControlPath").to_string()
        })?;
        parts.push("-o".into());
        parts.push("ControlMaster=auto".into());
        parts.push("-o".into());
        parts.push(format!("ControlPath={quoted}"));
    }
    Ok(parts.join(" "))
}

/// Format a remote `host:<quoted-path>` operand for rsync (POSIX shell-quoted so
/// spaces, quotes, `$`, and Hangul survive the remote shell on both GNU rsync
/// and macOS openrsync/2.6.9).
pub fn remote_operand(host: &str, path: &Path, trailing_slash: bool) -> Result<OsString, String> {
    if host.is_empty() || host.starts_with('-') || host.chars().any(|c| c.is_control() || c == ':')
    {
        return Err(crate::tr!(
            "올바르지 않은 원격 호스트: {host}",
            "Invalid remote host: {host}"
        ));
    }
    let mut raw = remote_bytes(path.as_os_str()).into_owned();
    if raw.is_empty() || raw.contains(&0) {
        return Err(crate::i18n::t("올바르지 않은 원격 경로", "Invalid remote path").to_string());
    }
    if trailing_slash && !raw.ends_with(b"/") {
        raw.push(b'/');
    }
    let quoted = String::from_utf8(sh_quote(&raw)).map_err(|_| {
        crate::i18n::t("UTF-8이 아닌 원격 경로", "Non-UTF-8 remote path").to_string()
    })?;
    Ok(OsString::from(format!("{host}:{quoted}")))
}

/// Build the full `rsync` argument vector (excluding the `"rsync"` program name).
pub fn build_argv(
    dir: Direction,
    target: &SshTarget,
    sources: &[PathBuf],
    dest_dir: &Path,
    cfg: &RsyncConfig,
) -> Result<Vec<OsString>, String> {
    if sources.is_empty() {
        return Err(crate::i18n::t("전송할 항목이 없음", "No items to transfer").to_string());
    }
    let mut args: Vec<OsString> = Vec::new();
    let mut short = String::from("-av");
    if cfg.compress {
        short.push('z');
    }
    args.push(OsString::from(short));
    if cfg.partial {
        args.push(OsString::from("--partial"));
    }
    args.push(OsString::from("--progress"));
    if cfg.respect_gitignore {
        args.push(OsString::from("--filter=:- .gitignore"));
    }
    for pat in &cfg.exclude {
        if pat.is_empty() || pat.contains('\0') || pat.contains('\n') || pat.contains('\r') {
            return Err(crate::tr!(
                "잘못된 제외 패턴: {pat:?}",
                "Invalid exclude pattern: {pat:?}"
            ));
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
            args.push(remote_operand(&target.host, dest_dir, true)?);
        }
        Direction::Download => {
            for src in sources {
                args.push(remote_operand(&target.host, src, false)?);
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

/// Outcome of executing an rsync process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunOutcome {
    Done { last_bytes: u64 },
    Cancelled,
    Failed(String),
}

/// Run `program` (`"rsync"` in production) with `args`, streaming `--progress`
/// updates to `on_progress` and killing the child immediately when `cancel` is set.
pub fn run_program(
    program: &str,
    args: &[OsString],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(Progress),
) -> RunOutcome {
    run_program_polling(program, args, |ev| {
        if let Some(p) = ev {
            on_progress(p);
        }
        cancel.load(Ordering::Relaxed)
    })
}

/// Like [`run_program`], driven by a single callback `poll(Option<Progress>) -> bool`
/// (returns `true` when cancelled) so callers holding a `&mut TransferCtl` need no
/// aliasing or `unsafe`.
pub fn run_program_polling(
    program: &str,
    args: &[OsString],
    mut poll: impl FnMut(Option<Progress>) -> bool,
) -> RunOutcome {
    if poll(None) {
        return RunOutcome::Cancelled;
    }
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return RunOutcome::Failed(format!("{program}: {e}")),
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (tx, rx) = std::sync::mpsc::channel::<Progress>();
    let out_handle = std::thread::spawn(move || {
        let Some(mut out) = stdout else { return };
        let mut buf = [0u8; 4096];
        let mut cur = Vec::new();
        while let Ok(n) = out.read(&mut buf) {
            if n == 0 {
                break;
            }
            for &b in &buf[..n] {
                if b == b'\r' || b == b'\n' {
                    if let Ok(s) = std::str::from_utf8(&cur)
                        && let Some(p) = parse_progress_line(s)
                    {
                        let _ = tx.send(p);
                    }
                    cur.clear();
                } else if cur.len() < 1024 {
                    cur.push(b);
                }
            }
        }
        if let Ok(s) = std::str::from_utf8(&cur)
            && let Some(p) = parse_progress_line(s)
        {
            let _ = tx.send(p);
        }
    });
    let err_handle = std::thread::spawn(move || {
        let mut err_buf = Vec::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_end(&mut err_buf);
        }
        err_buf
    });

    let mut last_bytes = 0u64;
    let status = loop {
        let mut cancelled = false;
        while let Ok(p) = rx.try_recv() {
            last_bytes = p.bytes;
            cancelled |= poll(Some(p));
        }
        if cancelled || poll(None) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_handle.join();
            let _ = err_handle.join();
            return RunOutcome::Cancelled;
        }
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(e) => break Err(e),
        }
    };
    let _ = out_handle.join();
    while let Ok(p) = rx.try_recv() {
        last_bytes = p.bytes;
        let _ = poll(Some(p));
    }
    let stderr_bytes = err_handle.join().unwrap_or_default();
    match status {
        Ok(st) if st.success() => RunOutcome::Done { last_bytes },
        Ok(st) => {
            let msg = crate::session::first_line(
                &stderr_bytes,
                &crate::tr!(
                    "rsync 종료 코드 {}",
                    "rsync exit code {}",
                    st.code().unwrap_or(-1)
                ),
            );
            RunOutcome::Failed(msg)
        }
        Err(e) => RunOutcome::Failed(format!("{program}: {e}")),
    }
}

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

    #[test]
    fn transport_decision_falls_back_when_disabled_move_or_missing() {
        let off = RsyncConfig::default();
        assert_eq!(
            decide_transport(&off, true, true, true, true),
            Transport::Fallback(FallbackReason::Disabled)
        );
        let on = RsyncConfig {
            enabled: true,
            ..RsyncConfig::default()
        };
        assert_eq!(
            decide_transport(&on, true, true, true, true),
            Transport::Rsync
        );
        assert_eq!(
            decide_transport(&on, false, true, true, true),
            Transport::Fallback(FallbackReason::NotCopy)
        );
        assert_eq!(
            decide_transport(&on, true, false, true, true),
            Transport::Fallback(FallbackReason::NotLocalRemote)
        );
        assert_eq!(
            decide_transport(&on, true, true, false, true),
            Transport::Fallback(FallbackReason::LocalMissing)
        );
        assert_eq!(
            decide_transport(&on, true, true, true, false),
            Transport::Fallback(FallbackReason::RemoteMissing)
        );
    }

    #[test]
    fn build_argv_upload_and_download_escape_remote_paths_and_options() {
        let cfg = RsyncConfig {
            enabled: true,
            compress: true,
            partial: true,
            respect_gitignore: true,
            exclude: vec!["node_modules".into(), ".git".into()],
        };
        let up = build_argv(
            Direction::Upload,
            &target(),
            &[PathBuf::from("/local/a b.txt")],
            Path::new("/srv/it's dir"),
            &cfg,
        )
        .unwrap();
        let strs: Vec<String> = up
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(strs[0], "-avz");
        assert!(strs.contains(&"--partial".to_string()));
        assert!(strs.contains(&"--progress".to_string()));
        assert!(strs.contains(&"--filter=:- .gitignore".to_string()));
        assert!(strs.contains(&"--exclude=node_modules".to_string()));
        assert!(strs.contains(&"--exclude=.git".to_string()));
        let e_idx = strs.iter().position(|s| s == "-e").unwrap();
        assert!(strs[e_idx + 1].contains("-p 2222"));
        assert!(strs[e_idx + 1].contains("ControlPath='/tmp/hdir cm/sock'"));
        assert_eq!(strs.last().unwrap(), "web:'/srv/it'\\''s dir/'");

        let down = build_argv(
            Direction::Download,
            &target(),
            &[PathBuf::from("/srv/한 글/a'b.log")],
            Path::new("/tmp/dst"),
            &cfg,
        )
        .unwrap();
        let dstrs: Vec<String> = down
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert!(dstrs.contains(&"web:'/srv/한 글/a'\\''b.log'".to_string()));

        // Bad exclude pattern with newline is rejected
        let bad = RsyncConfig {
            enabled: true,
            exclude: vec!["foo\nbar".into()],
            ..RsyncConfig::default()
        };
        assert!(
            build_argv(
                Direction::Upload,
                &target(),
                &[PathBuf::from("/a")],
                Path::new("/b"),
                &bad
            )
            .is_err()
        );
    }

    #[test]
    fn parse_progress_line_handles_commas_and_trailing_xfr() {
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
    }

    #[cfg(unix)]
    #[test]
    fn run_program_streams_progress_and_cancels_cleanly() {
        let cancel = AtomicBool::new(false);
        let mut seen = Vec::new();
        let args = vec![
            OsString::from("-c"),
            OsString::from(
                "printf '  512  50%%  1.00MB/s  0:00:01\\r  1024 100%%  2.00MB/s  0:00:00\\n'",
            ),
        ];
        let out = run_program("/bin/sh", &args, &cancel, |p| seen.push(p));
        assert_eq!(out, RunOutcome::Done { last_bytes: 1024 });
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].percent, 50);
        assert_eq!(seen[1].percent, 100);

        // Cancel stops a long-running child promptly
        let cancel2 = AtomicBool::new(false);
        let c_bg = std::sync::Arc::new(AtomicBool::new(false));
        let c_trigger = std::sync::Arc::clone(&c_bg);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            c_trigger.store(true, Ordering::Relaxed);
        });
        let slow = vec![OsString::from("-c"), OsString::from("sleep 10")];
        let start = std::time::Instant::now();
        let out2 = run_program("/bin/sh", &slow, &c_bg, |_| {});
        let _ = cancel2;
        assert_eq!(out2, RunOutcome::Cancelled);
        assert!(start.elapsed() < Duration::from_secs(3));
    }
}
