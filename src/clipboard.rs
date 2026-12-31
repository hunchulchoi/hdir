//! Copying text to the clipboard: OSC 52 (works over SSH and in tmux) or an
//! OS command (`pbcopy`, `wl-copy`, `xclip`, `xsel`, `clip.exe`).
//!
//! Everything that decides or builds something is a pure function; only
//! [`RealRunner`] and [`write_osc52`] touch the outside.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Largest OSC 52 payload, counted in base64 characters (about 56 KB of
/// text). Terminals cap the sequence at different sizes (xterm keeps about
/// 100000 bytes); this stays well under the common ones. Anything longer is
/// refused instead of cut, so a path is never half copied.
pub const MAX_BASE64: usize = 74994;

/// How long an OS clipboard command may run before it is killed.
pub const OS_TIMEOUT: Duration = Duration::from_secs(3);

/// The same for the ones of Wayland, which may wait for good (see
/// [`misses_xclip`]), when there is another behind: what works is done at once.
const SOON: Duration = Duration::from_secs(1);

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 (RFC 4648) with `=` padding.
pub fn base64(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let idx = |shift: u32| STANDARD[((n >> shift) & 63) as usize] as char;
        out.push(idx(18));
        out.push(idx(12));
        out.push(if chunk.len() > 1 { idx(6) } else { '=' });
        out.push(if chunk.len() > 2 { idx(0) } else { '=' });
    }
    out
}

/// How the OSC 52 sequence is carried to the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    Plain,
    /// tmux passthrough: `ESC P tmux; <sequence with ESC doubled> ESC \`.
    Tmux,
}

/// The payload does not fit in one OSC 52 sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLarge;

/// `ESC ] 52 ; c ; <base64> BEL`. BEL ends the sequence rather than ST
/// (`ESC \`) because every terminal that knows OSC 52 accepts it, and it
/// needs no extra escaping inside the tmux passthrough.
pub fn osc52(payload: &[u8], wrap: Wrap) -> Result<Vec<u8>, TooLarge> {
    let b64 = base64(payload);
    if b64.len() > MAX_BASE64 {
        return Err(TooLarge);
    }
    let mut seq = Vec::with_capacity(b64.len() + 8);
    seq.extend_from_slice(b"\x1b]52;c;");
    seq.extend_from_slice(b64.as_bytes());
    seq.push(0x07);
    Ok(match wrap {
        Wrap::Plain => seq,
        Wrap::Tmux => {
            let mut out = b"\x1bPtmux;".to_vec();
            for b in seq {
                if b == 0x1b {
                    out.push(0x1b);
                }
                out.push(b);
            }
            out.extend_from_slice(b"\x1b\\");
            out
        }
    })
}

/// What to send for `wrap`. In tmux both forms go out, the passthrough one
/// (it needs `allow-passthrough on`) and then the plain one (it needs
/// `set-clipboard on`): tmux drops the form it is not set up for, so the text
/// arrives with either setting.
pub fn emit(payload: &[u8], wrap: Wrap) -> Result<Vec<u8>, TooLarge> {
    let mut out = osc52(payload, wrap)?;
    if wrap == Wrap::Tmux {
        out.extend(osc52(payload, Wrap::Plain)?);
    }
    Ok(out)
}

/// Write an already built sequence to the terminal side of the program.
pub fn write_osc52(out: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    out.write_all(bytes)?;
    out.flush()
}

/// The `clipboard` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// OSC 52 inside an SSH session, the OS command otherwise.
    #[default]
    Auto,
    /// Always OSC 52.
    Osc52,
    /// Only the OS command.
    Off,
}

/// Config value: `auto` (default, also empty), `osc52` or `off`,
/// case-insensitive.
pub fn parse_setting(v: &str) -> Result<Mode, String> {
    match v.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(Mode::Auto),
        "osc52" => Ok(Mode::Osc52),
        "off" => Ok(Mode::Off),
        _ => Err(format!(
            "{}: {v}",
            crate::i18n::t(
                "clipboard 값은 auto, osc52, off 중 하나여야 함",
                "clipboard must be auto, osc52 or off"
            )
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Linux,
    Windows,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        }
    }
}

/// What the clipboard command reads from stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// UTF-16LE, which `clip.exe` needs to keep Hangul intact. No BOM:
    /// `clip.exe` would keep it as a first character U+FEFF.
    Utf16Le,
}

/// An OS clipboard command; it reads the text from stdin, never from args.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsCommand {
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub encoding: Encoding,
    /// Variables set for the command.
    pub env: &'static [(&'static str, &'static str)],
    /// Variables removed for the command (after `env`).
    pub unset: &'static [&'static str],
}

/// The commands for `platform`, the best first; `have` says whether a program
/// is installed. On Linux a tool counts only with its display (`wayland`,
/// `x11`): without one it is installed but can only fail. In WSL the
/// clipboard is that of Windows, whose own program is on the PATH there.
pub fn os_commands(
    platform: Platform,
    wayland: bool,
    x11: bool,
    have: impl Fn(&str) -> bool,
) -> Vec<OsCommand> {
    let utf8 = |program, args| OsCommand {
        program,
        args,
        encoding: Encoding::Utf8,
        env: &[],
        unset: &[],
    };
    let windows = OsCommand {
        encoding: Encoding::Utf16Le,
        ..utf8("clip.exe", &[])
    };
    let all = match platform {
        // pbcopy decodes stdin by the locale; with none (launchd, `env -i`)
        // Hangul turns into mojibake, and LC_ALL would win over LC_CTYPE.
        Platform::Mac => vec![OsCommand {
            env: &[("LC_CTYPE", "UTF-8")],
            unset: &["LC_ALL"],
            ..utf8("pbcopy", &[])
        }],
        Platform::Windows => vec![windows],
        Platform::Linux => {
            let mut all = vec![windows];
            if wayland {
                all.push(utf8("wl-copy", &[]));
            }
            if x11 {
                all.push(utf8("xclip", &["-selection", "clipboard"]));
                all.push(utf8("xsel", &["--clipboard", "--input"]));
            }
            all
        }
    };
    all.into_iter().filter(|c| have(c.program)).collect()
}

/// Would xclip help? `wl-copy` alone is here, which waits for good where the
/// desktop gives it no focus (GNOME), and there is a display for xclip.
pub fn misses_xclip(cmds: &[OsCommand], x11: bool) -> bool {
    x11 && matches!(cmds, [one] if one.program == "wl-copy")
}

/// The programs that did not answer, while hdir runs.
pub type Slow = std::sync::Mutex<Vec<&'static str>>;

/// Copy with the first of `cmds` that does it. One that failed is asked last
/// from then on. Blocking.
pub fn copy(
    runner: &dyn ClipRunner,
    cmds: &[OsCommand],
    text: &str,
    slow: &Slow,
) -> Result<(), String> {
    let failed = |program| slow.lock().unwrap().contains(&program);
    let mut cmds: Vec<_> = cmds.iter().collect();
    cmds.sort_by_key(|cmd| failed(cmd.program));
    let mut why = Vec::new();
    for (i, cmd) in cmds.iter().enumerate() {
        let data = encode_stdin(cmd.encoding, text);
        let last = i + 1 == cmds.len();
        let done = match cmd.program == "wl-copy" && !last {
            true => runner.run_soon(cmd, data),
            false => runner.run(cmd, data),
        };
        let Err(e) = done else {
            return Ok(());
        };
        why.push(e);
        if !failed(cmd.program) {
            slow.lock().unwrap().push(cmd.program);
        }
    }
    Err(why.join(", "))
}

/// The command that writes what is on the clipboard to stdout, where `copy`
/// (see [`os_commands`]) puts it there. None on Windows: `read_system`.
pub fn read_command(copy: &OsCommand) -> Option<OsCommand> {
    let (program, args): (_, &'static [&'static str]) = match copy.program {
        "pbcopy" => ("pbpaste", &[]),
        "wl-copy" => ("wl-paste", &["--no-newline", "--type", "text"]),
        "xclip" => ("xclip", &["-selection", "clipboard", "-o"]),
        "xsel" => ("xsel", &["--clipboard", "--output"]),
        _ => return None,
    };
    Some(OsCommand {
        program,
        args,
        ..copy.clone()
    })
}

/// The text on Windows' clipboard. Blocks up to `timeout` while another
/// program has it open.
#[cfg(windows)]
pub fn read_system(timeout: Duration) -> Result<String, String> {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    const UNICODE_TEXT: u32 = 13;

    let failed = || std::io::Error::last_os_error().to_string();
    let until = std::time::Instant::now() + timeout;
    // SAFETY: no window has to be named to read
    while unsafe { OpenClipboard(std::ptr::null_mut()) } == 0 {
        if std::time::Instant::now() >= until {
            return Err(failed());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // SAFETY: the clipboard is open, and closed only behind the last use of
    // what is in it; no more is read than the block holds
    let text = unsafe {
        let data = GetClipboardData(UNICODE_TEXT);
        let start = if data.is_null() {
            std::ptr::null_mut()
        } else {
            GlobalLock(data)
        };
        if start.is_null() {
            None
        } else {
            let units = (GlobalSize(data) / 2).min(MAX_READ + 1);
            let text = std::slice::from_raw_parts(start.cast::<u16>(), units).to_vec();
            GlobalUnlock(data);
            Some(text)
        }
    };
    // SAFETY: this thread opened it
    unsafe { CloseClipboard() };
    // (no text on it, as with a picture: nothing to paste)
    text.map_or(Ok(String::new()), |t| text_from_units(&t))
}

/// UTF-16 up to the zero that ends it.
#[cfg_attr(not(windows), allow(dead_code))]
fn text_from_units(units: &[u16]) -> Result<String, String> {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let text = String::from_utf16_lossy(&units[..end]);
    if end > MAX_READ || text.len() > MAX_READ {
        return Err(too_much());
    }
    Ok(text)
}

fn too_much() -> String {
    crate::i18n::t("클립보드의 글이 너무 큼", "Too much text on the clipboard").into()
}

/// Read plain text from the OS clipboard (macOS `pbpaste`, Linux
/// `wl-paste`/`xclip`/`xsel`, Windows native clipboard).
pub fn read_text(timeout: Duration) -> Result<String, String> {
    #[cfg(windows)]
    {
        read_system(timeout)
    }
    #[cfg(not(windows))]
    {
        let env = ClipEnv::detect();
        if env.os.is_empty() {
            return Err(crate::i18n::t(
                "클립보드 도구를 찾을 수 없음 (wl-paste·xclip·xsel 중 하나를 설치하세요)",
                "No clipboard tool found (install wl-paste, xclip, or xsel)",
            )
            .into());
        }
        let cmds = read_commands(&env.os);
        if cmds.is_empty() {
            return Err(crate::i18n::t(
                "클립보드 읽기를 지원하지 않는 환경임",
                "Clipboard read is not supported here",
            )
            .into());
        }
        read_first(&cmds, timeout)
    }
}

/// [`read_command`] of each that has one.
pub fn read_commands(copy: &[OsCommand]) -> Vec<OsCommand> {
    copy.iter().filter_map(read_command).collect()
}

/// How long `program` may take. `last`: there is none behind it.
fn read_time(program: &str, last: bool, timeout: Duration) -> Duration {
    match program == "wl-paste" && !last {
        true => timeout.min(SOON),
        false => timeout,
    }
}

/// [`read`] with the first of `cmds` that has text. (Nothing there and a tool
/// that cannot read here look the same.)
pub fn read_first(cmds: &[OsCommand], timeout: Duration) -> Result<String, String> {
    let mut came = Err("?".into());
    for (i, cmd) in cmds.iter().enumerate() {
        let last = i + 1 == cmds.len();
        match read(cmd, read_time(cmd.program, last, timeout)) {
            Ok(text) if !text.is_empty() => return Ok(text),
            // (it is empty, whatever the next one fails at)
            Err(_) if came.is_ok() => {}
            other => came = other,
        }
    }
    came
}

/// The most text taken from the clipboard at once.
pub const MAX_READ: usize = 1 << 20;

/// What `cmd` (see [`read_command`]) writes. Blocks up to `timeout`: the
/// clipboard may belong to a program that does not answer.
pub fn read(cmd: &OsCommand, timeout: Duration) -> Result<String, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let failed = |e: &dyn std::fmt::Display| format!("{}: {e}", cmd.program);
    let mut command = Command::new(cmd.program);
    command.args(cmd.args).envs(cmd.env.iter().copied());
    for name in cmd.unset {
        command.env_remove(name);
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failed(&e))?;
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(pipe) = child.stdout.take() {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let done = pipe.take(MAX_READ as u64 + 1).read_to_end(&mut text);
            let _ = tx.send(done.map(|_| text));
        });
    }
    let got = rx.recv_timeout(timeout);
    // it is done, or too slow, or has more to say than is wanted
    let _ = child.kill();
    let _ = child.wait();
    let text = got
        .map_err(|_| failed(&"timeout"))?
        .map_err(|e| failed(&e))?;
    if text.len() > MAX_READ {
        return Err(too_much());
    }
    String::from_utf8(text).map_err(|_| {
        crate::i18n::t(
            "클립보드에 있는 것이 글이 아님",
            "What is on the clipboard is not text",
        )
        .into()
    })
}

/// The bytes to feed the command's stdin.
pub fn encode_stdin(encoding: Encoding, text: &str) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => text.as_bytes().to_vec(),
        Encoding::Utf16Le => text.encode_utf16().flat_map(u16::to_le_bytes).collect(),
    }
}

/// Whether `program` is an existing file in one of the `PATH` folders.
pub fn on_path(program: &str, path: Option<&OsStr>) -> bool {
    path.is_some_and(|p| std::env::split_paths(p).any(|d| d.join(program).is_file()))
}

/// The facts the choice of method depends on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClipEnv {
    /// hdir itself runs inside an SSH session.
    pub ssh: bool,
    pub tmux: bool,
    /// The best first; the others are for when it does not answer.
    pub os: Vec<OsCommand>,
    /// See [`misses_xclip`].
    pub misses_xclip: bool,
}

impl ClipEnv {
    pub fn detect() -> Self {
        let set = |k| std::env::var_os(k).is_some_and(|v| !v.is_empty());
        let platform = Platform::current();
        let path = std::env::var_os("PATH");
        let x11 = set("DISPLAY");
        let os = os_commands(platform, set("WAYLAND_DISPLAY"), x11, |p| {
            on_path(p, path.as_deref())
        });
        ClipEnv {
            ssh: set("SSH_TTY") || set("SSH_CONNECTION"),
            tmux: set("TMUX"),
            misses_xclip: misses_xclip(&os, x11),
            os,
        }
    }
}

/// Whether the clipboard hdir can read here is not the user's: over ssh it
/// is the server's own. (On Linux a tool that reads counts only with a
/// display, and in an ssh session that is the user's, forwarded.)
pub fn is_the_servers(env: &ClipEnv, platform: Platform) -> bool {
    env.ssh && (platform != Platform::Linux || read_commands(&env.os).is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Osc52(Wrap),
    Os(Vec<OsCommand>),
    /// `off` (or `auto` with nothing else) and no OS command.
    Unavailable,
}

pub fn decide(mode: Mode, env: &ClipEnv) -> Method {
    let wrap = if env.tmux { Wrap::Tmux } else { Wrap::Plain };
    match (mode, &env.os[..]) {
        (Mode::Off, []) => Method::Unavailable,
        (Mode::Off, os) => Method::Os(os.to_vec()),
        (Mode::Osc52, _) | (_, []) => Method::Osc52(wrap),
        (Mode::Auto, _) if env.ssh => Method::Osc52(wrap),
        (Mode::Auto, os) => Method::Os(os.to_vec()),
    }
}

/// A name that cannot be copied safely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BadPath {
    NotUtf8,
    /// Newline or another control character: pasted, it would split the line
    /// or run in a shell.
    Control,
}

/// The full path of `name` in `cwd`; a remote path always joins with `/`.
pub fn full_path(cwd: &Path, name: &OsStr, remote: bool) -> PathBuf {
    if !remote {
        // a name ending in a dot or space only works pasted as `\\?\...`
        return crate::platform::join_exact(cwd, name);
    }
    let mut s: OsString = cwd.as_os_str().to_owned();
    if !s.to_string_lossy().ends_with('/') {
        s.push("/");
    }
    s.push(name);
    PathBuf::from(s)
}

/// How a path is formatted when copied to the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathFormat {
    /// Full path (`cwd/name`).
    Absolute,
    /// Relative to a base folder (project root if found, else file name).
    Relative,
    /// File name only.
    Name,
    /// Remote `host:/path` (falls back to full path when no host is given).
    Remote,
}

/// Separator used when joining multiple copied paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinSep {
    Newline,
    Space,
}

impl JoinSep {
    pub fn as_str(self) -> &'static str {
        match self {
            JoinSep::Newline => "\n",
            JoinSep::Space => " ",
        }
    }
}

/// Walk up from `dir` looking for a `.git` directory or file (worktree).
pub fn project_root(dir: &Path) -> Option<PathBuf> {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        cur = d.parent();
    }
    None
}

fn is_forbidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
        )
}

fn check_text(s: &str) -> Result<String, BadPath> {
    if s.chars().any(is_forbidden_char) {
        return Err(BadPath::Control);
    }
    Ok(s.to_owned())
}

fn check_os(s: &OsStr) -> Result<String, BadPath> {
    let utf8 = s.to_str().ok_or(BadPath::NotUtf8)?;
    check_text(utf8)
}

/// Format a single entry path according to `format`.
pub fn format_path(
    cwd: &Path,
    name: &OsStr,
    format: PathFormat,
    base: Option<&Path>,
    remote_host: Option<&str>,
) -> Result<String, BadPath> {
    let is_remote = remote_host.is_some();
    match format {
        PathFormat::Absolute => {
            let p = full_path(cwd, name, is_remote);
            check_os(p.as_os_str())
        }
        PathFormat::Name => check_os(name),
        PathFormat::Relative => {
            let p = full_path(cwd, name, is_remote);
            let rel = base.and_then(|b| p.strip_prefix(b).ok());
            match rel {
                Some(r) if !r.as_os_str().is_empty() => {
                    if is_remote {
                        check_os(r.as_os_str())
                    } else {
                        // Rebuild from components so mixed `/` and `\` normalize to the platform separator.
                        let norm: PathBuf = r.components().collect();
                        check_os(norm.as_os_str())
                    }
                }
                _ => check_os(name),
            }
        }
        PathFormat::Remote => match remote_host {
            Some(host) => {
                let p = full_path(cwd, name, true);
                let path_str = check_os(p.as_os_str())?;
                check_text(&format!("{host}:{path_str}"))
            }
            None => {
                let p = full_path(cwd, name, false);
                check_os(p.as_os_str())
            }
        },
    }
}

/// Quote one path for space-separated pasting into a shell.
/// Plain safe paths stay unquoted so `a.rs src/b.rs` stays readable.
pub fn quote_for_shell(s: &str, windows: bool) -> String {
    let safe = !s.is_empty()
        && !s.starts_with('-')
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '/' | '.' | '_' | '-' | ':' | '+')
                || (windows && c == '\\')
        });
    if safe {
        return s.to_owned();
    }
    if windows {
        // PowerShell treats U+2018, U+2019, U+201A, and U+201B as single quotes too.
        let mut out = String::with_capacity(s.len() + 2);
        out.push('\'');
        for c in s.chars() {
            if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
                out.push(c);
            }
            out.push(c);
        }
        out.push('\'');
        out
    } else {
        String::from_utf8(crate::remote::sh_quote(s.as_bytes()))
            .expect("sh_quote preserves valid UTF-8")
    }
}

/// Join already-formatted path strings with `sep`. One bad item rejects all.
/// `JoinSep::Space` shell-quotes items that contain whitespace or special chars.
pub fn format_many(items: &[String], sep: JoinSep) -> Result<String, BadPath> {
    let mut out = String::new();
    for (i, s) in items.iter().enumerate() {
        if s.chars().any(is_forbidden_char) {
            return Err(BadPath::Control);
        }
        if i > 0 {
            out.push_str(sep.as_str());
        }
        if sep == JoinSep::Space {
            out.push_str(&quote_for_shell(s, cfg!(windows)));
        } else {
            out.push_str(s);
        }
    }
    Ok(out)
}

/// The paths joined by newlines. One bad path rejects them all.
pub fn join_paths(paths: &[PathBuf]) -> Result<String, BadPath> {
    let mut out = String::new();
    for (i, p) in paths.iter().enumerate() {
        let s = p.to_str().ok_or(BadPath::NotUtf8)?;
        if s.chars().any(is_forbidden_char) {
            return Err(BadPath::Control);
        }
        if i > 0 {
            out.push('\n');
        }
        out.push_str(s);
    }
    Ok(out)
}

/// Runs an OS clipboard command. Blocking; call it off the UI thread.
pub trait ClipRunner: Send + Sync {
    fn run(&self, cmd: &OsCommand, stdin: Vec<u8>) -> Result<(), String>;

    /// The same, and not waited for long: there is another behind it.
    fn run_soon(&self, cmd: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        self.run(cmd, stdin)
    }
}

/// Spawns the command directly (no shell), stdout/stderr discarded.
pub struct RealRunner {
    pub timeout: Duration,
}

impl ClipRunner for RealRunner {
    fn run_soon(&self, cmd: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        let timeout = self.timeout.min(SOON);
        RealRunner { timeout }.run(cmd, stdin)
    }

    fn run(&self, cmd: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
        use std::process::{Command, Stdio};
        let mut command = Command::new(cmd.program);
        command.args(cmd.args).envs(cmd.env.iter().copied());
        for name in cmd.unset {
            command.env_remove(name);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{}: {e}", cmd.program))?;
        if let Some(mut pipe) = child.stdin.take() {
            // A separate thread, so a command that never reads cannot hold
            // up the timeout below.
            std::thread::spawn(move || {
                let _ = pipe.write_all(&stdin);
            });
        }
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(st)) if st.success() => return Ok(()),
                Ok(Some(st)) => return Err(format!("{}: {st}", cmd.program)),
                Ok(None) if start.elapsed() >= self.timeout => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{}: timeout", cmd.program));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(e) => return Err(format!("{}: {e}", cmd.program)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn what_is_copied_is_read_back_with_the_partner_of_the_command() {
        let of = |platform, wayland, x11, tool: &'static str| {
            let copy = os_commands(platform, wayland, x11, |p| p == tool);
            read_command(&copy[0]).map(|c| (c.program, c.args.join(" "), c.env))
        };
        let utf8: &[_] = &[("LC_CTYPE", "UTF-8")];
        let none: &[_] = &[];
        assert_eq!(
            of(Platform::Mac, false, false, "pbcopy"),
            Some(("pbpaste", String::new(), utf8))
        );
        assert_eq!(
            of(Platform::Linux, true, false, "wl-copy"),
            Some(("wl-paste", "--no-newline --type text".into(), none))
        );
        assert_eq!(
            of(Platform::Linux, false, true, "xclip"),
            Some(("xclip", "-selection clipboard -o".into(), none))
        );
        assert_eq!(
            of(Platform::Linux, false, true, "xsel"),
            Some(("xsel", "--clipboard --output".into(), none))
        );
        assert_eq!(of(Platform::Windows, false, false, "clip.exe"), None);
    }

    #[test]
    fn the_text_of_windows_ends_at_its_zero() {
        let of = |s: &str| text_from_units(&s.encode_utf16().collect::<Vec<_>>());
        assert_eq!(of("한글\r\n😀\0rest").as_deref(), Ok("한글\r\n😀"));
        assert_eq!(of("no end").as_deref(), Ok("no end"));
        assert_eq!(of("").as_deref(), Ok(""));
        assert_eq!(text_from_units(&[0xD800, 0]).as_deref(), Ok("\u{fffd}"));
        assert!(of(&"a".repeat(MAX_READ)).is_ok());
        assert!(of(&"a".repeat(MAX_READ + 1)).is_err());
        assert!(of(&"한".repeat(MAX_READ / 2)).is_err(), "counted as UTF-8");
    }

    #[cfg(unix)]
    #[test]
    fn a_read_gives_text_or_says_why_not() {
        let sh = |script: &'static str, wait| {
            let cmd = OsCommand {
                program: "sh",
                args: Box::leak(Box::new(["-c", script])),
                encoding: Encoding::Utf8,
                env: &[],
                unset: &[],
            };
            read(&cmd, Duration::from_millis(wait))
        };
        assert_eq!(sh("printf '한글\\nb'", 20_000).unwrap(), "한글\nb");
        assert_eq!(sh("exit 1", 20_000).unwrap(), "", "nothing is there");
        assert!(sh("printf '\\377\\376'", 20_000).is_err(), "no text");
        let start = Instant::now();
        assert!(sh("exec sleep 30", 100).unwrap_err().contains("timeout"));
        // without end: cut off where it is too much
        assert!(sh("exec yes", 20_000).is_err());
        assert!(start.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn base64_matches_the_rfc_vectors_and_pads() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64("한글".as_bytes()), "7ZWc6riA");
        assert_eq!(base64(&[0xFF]), "/w==");
        assert_eq!(base64(&[0xFF, 0xFF]), "//8=");
        assert_eq!(base64(&[0xFF, 0xFF, 0xFF]), "////");
    }

    #[test]
    fn osc52_plain_and_tmux_bytes() {
        assert_eq!(
            osc52(b"foo", Wrap::Plain).unwrap(),
            b"\x1b]52;c;Zm9v\x07".to_vec()
        );
        assert_eq!(
            osc52(b"foo", Wrap::Tmux).unwrap(),
            b"\x1bPtmux;\x1b\x1b]52;c;Zm9v\x07\x1b\\".to_vec()
        );
        assert_eq!(osc52(b"", Wrap::Plain).unwrap(), b"\x1b]52;c;\x07".to_vec());
    }

    #[test]
    fn osc52_carries_newlines_inside_base64() {
        let got = osc52(b"/a b\n/c", Wrap::Plain).unwrap();
        assert_eq!(
            got,
            format!("\x1b]52;c;{}\x07", base64(b"/a b\n/c")).into_bytes()
        );
        assert!(!got[..got.len() - 1].contains(&b'\n'));
    }

    #[test]
    fn osc52_limit_is_exact() {
        // 56244 bytes -> 74992 base64 characters, the most that fits.
        assert!(osc52(&vec![b'a'; 56244], Wrap::Plain).is_ok());
        assert!(osc52(&vec![b'a'; 56244], Wrap::Tmux).is_ok());
        assert_eq!(osc52(&vec![b'a'; 56245], Wrap::Plain), Err(TooLarge));
        assert_eq!(osc52(&vec![b'a'; 56245], Wrap::Tmux), Err(TooLarge));
    }

    #[test]
    fn write_osc52_writes_every_byte() {
        let mut sink = Vec::new();
        write_osc52(&mut sink, b"\x1b]52;c;Zg==\x07").unwrap();
        assert_eq!(sink, b"\x1b]52;c;Zg==\x07");
    }

    #[test]
    fn setting_parses_and_rejects() {
        assert_eq!(parse_setting("auto"), Ok(Mode::Auto));
        assert_eq!(parse_setting(""), Ok(Mode::Auto));
        assert_eq!(parse_setting(" OSC52 "), Ok(Mode::Osc52));
        assert_eq!(parse_setting("off"), Ok(Mode::Off));
        let e = parse_setting("on").unwrap_err();
        assert!(e.contains("clipboard") && e.ends_with(": on"), "{e}");
    }

    fn pbcopy() -> OsCommand {
        os_commands(Platform::Mac, false, false, |_| true).remove(0)
    }

    #[test]
    fn method_table() {
        let mut rows = 0;
        for mode in [Mode::Auto, Mode::Osc52, Mode::Off] {
            for ssh in [false, true] {
                for tmux in [false, true] {
                    for os in [vec![], vec![pbcopy()]] {
                        let env = ClipEnv {
                            ssh,
                            tmux,
                            os: os.clone(),
                            ..Default::default()
                        };
                        let wrap = if tmux { Wrap::Tmux } else { Wrap::Plain };
                        let want = match (mode, ssh, os.is_empty()) {
                            (Mode::Off, _, true) => Method::Unavailable,
                            (Mode::Off, _, false) => Method::Os(os),
                            (Mode::Osc52, _, _) => Method::Osc52(wrap),
                            (Mode::Auto, true, _) => Method::Osc52(wrap),
                            (Mode::Auto, false, false) => Method::Os(os),
                            (Mode::Auto, false, true) => Method::Osc52(wrap),
                        };
                        assert_eq!(decide(mode, &env), want, "{mode:?} ssh={ssh} tmux={tmux}");
                        rows += 1;
                    }
                }
            }
        }
        assert_eq!(rows, 24);
    }

    fn programs(cmds: &[OsCommand]) -> Vec<&'static str> {
        cmds.iter().map(|c| c.program).collect()
    }

    #[test]
    fn os_commands_per_platform() {
        let all = |_: &str| true;
        let c = pbcopy();
        assert_eq!(
            (c.program, c.args, c.encoding),
            ("pbcopy", &[][..], Encoding::Utf8)
        );
        // pbcopy reads stdin by the locale: without one Hangul comes out as
        // mojibake, and LC_ALL would win over LC_CTYPE
        assert_eq!(c.env, &[("LC_CTYPE", "UTF-8")][..]);
        assert_eq!(c.unset, &["LC_ALL"][..]);
        let c = &os_commands(Platform::Windows, false, false, all)[0];
        assert_eq!((c.program, c.encoding), ("clip.exe", Encoding::Utf16Le));
        assert!(c.env.is_empty() && c.unset.is_empty());
        // each is there for when the one before does not answer
        let linux = |p: &str| p != "clip.exe";
        assert_eq!(
            programs(&os_commands(Platform::Linux, true, true, linux)),
            ["wl-copy", "xclip", "xsel"]
        );
        let x11 = os_commands(Platform::Linux, false, true, linux);
        assert_eq!(programs(&x11), ["xclip", "xsel"]);
        assert_eq!(x11[0].args, ["-selection", "clipboard"]);
        assert_eq!(x11[1].args, ["--clipboard", "--input"]);
        for platform in [Platform::Linux, Platform::Mac, Platform::Windows] {
            assert!(os_commands(platform, true, true, |_| false).is_empty());
        }
    }

    /// Linux on Windows (WSL): the clipboard is that of Windows, which its
    /// own program always reaches, with a display or without.
    #[test]
    fn in_wsl_the_program_of_windows_comes_first() {
        let wsl = os_commands(Platform::Linux, true, true, |_| true);
        assert_eq!(programs(&wsl), ["clip.exe", "wl-copy", "xclip", "xsel"]);
        assert_eq!(wsl[0].encoding, Encoding::Utf16Le);
        let bare = os_commands(Platform::Linux, false, false, |_| true);
        assert_eq!(programs(&bare), ["clip.exe"]);
    }

    /// A console or a bare tmux has no display: xclip is installed but can
    /// only fail there, so it is not a clipboard.
    #[test]
    fn linux_without_a_display_has_no_os_command() {
        let linux = |p: &str| p != "clip.exe";
        assert!(os_commands(Platform::Linux, false, false, linux).is_empty());
        // wayland only: wl-copy, never the X11 tools
        assert_eq!(
            programs(&os_commands(Platform::Linux, true, false, linux)),
            ["wl-copy"]
        );
    }

    /// xclip helps where wl-copy may wait for good, and only with a display.
    #[test]
    fn xclip_is_missed_only_where_it_would_help() {
        let wl_copy = |p: &str| p == "wl-copy";
        assert!(misses_xclip(
            &os_commands(Platform::Linux, true, true, wl_copy),
            true
        ));
        assert!(!misses_xclip(
            &os_commands(Platform::Linux, true, false, wl_copy),
            false
        ));
        let both = os_commands(Platform::Linux, true, true, |p| p != "clip.exe");
        assert!(!misses_xclip(&both, true));
        assert!(!misses_xclip(&[pbcopy()], true) && !misses_xclip(&[], true));
    }

    /// Those named in `fail` do not answer.
    struct Known {
        fail: Vec<&'static str>,
        asked: Mutex<Vec<(&'static str, bool)>>,
    }

    impl ClipRunner for Known {
        fn run(&self, cmd: &OsCommand, _: Vec<u8>) -> Result<(), String> {
            self.asked.lock().unwrap().push((cmd.program, false));
            match self.fail.contains(&cmd.program) {
                true => Err(format!("{}: timeout", cmd.program)),
                false => Ok(()),
            }
        }

        fn run_soon(&self, cmd: &OsCommand, stdin: Vec<u8>) -> Result<(), String> {
            let done = self.run(cmd, stdin);
            self.asked.lock().unwrap().last_mut().unwrap().1 = true;
            done
        }
    }

    #[test]
    fn the_next_command_copies_when_one_does_not_answer() {
        let cmds = os_commands(Platform::Linux, true, true, |p| p != "clip.exe");
        let slow = Slow::default();
        let mut with = Known {
            fail: vec!["wl-copy"],
            asked: Mutex::default(),
        };
        let asked = |with: &Known| std::mem::take(&mut *with.asked.lock().unwrap());
        assert_eq!(copy(&with, &cmds, "x", &slow), Ok(()));
        // (nobody waits long for the one that may never answer)
        assert_eq!(asked(&with), [("wl-copy", true), ("xclip", false)]);
        // it is not asked first again
        assert_eq!(copy(&with, &cmds, "x", &slow), Ok(()));
        assert_eq!(asked(&with), [("xclip", false)]);
        // and all are asked before it is given up
        with.fail = vec!["wl-copy", "xclip", "xsel"];
        let why = copy(&with, &cmds, "x", &slow).unwrap_err();
        let last = [("xclip", false), ("xsel", false), ("wl-copy", false)];
        assert_eq!(asked(&with), last);
        assert_eq!(why, "xclip: timeout, xsel: timeout, wl-copy: timeout");
        assert!(copy(&with, &[], "x", &slow).is_err());
        // that of Windows may need a while to start from Linux
        let wsl = os_commands(Platform::Linux, true, true, |_| true);
        with.fail = vec!["clip.exe"];
        assert_eq!(copy(&with, &wsl, "x", &Slow::default()), Ok(()));
        assert_eq!(asked(&with), [("clip.exe", false), ("wl-copy", true)]);
    }

    #[cfg(unix)]
    #[test]
    fn a_read_goes_on_to_the_next_command_too() {
        let sh = |script: &'static str| OsCommand {
            program: "sh",
            args: Box::leak(Box::new(["-c", script])),
            encoding: Encoding::Utf8,
            env: &[],
            unset: &[],
        };
        let (long, short) = (Duration::from_secs(60), Duration::from_millis(300));
        let cmds = [sh("exec sleep 50"), sh("printf b"), sh("printf c")];
        assert_eq!(read_first(&cmds, short).as_deref(), Ok("b"));
        // one that has nothing may be one that cannot read here
        let none = || sh("exit 1");
        assert_eq!(
            read_first(&[none(), sh("printf c")], long).as_deref(),
            Ok("c")
        );
        assert_eq!(read_first(&[none(), none()], long).as_deref(), Ok(""));
        let cmds = [none(), sh("exec sleep 50")];
        assert_eq!(read_first(&cmds, short).as_deref(), Ok(""));
        let why = read_first(&[sh("exec sleep 50")], short).unwrap_err();
        assert!(why.contains("timeout"), "{why}");
        // only the one of Wayland may never answer
        assert_eq!(read_time("wl-paste", false, long), SOON);
        assert_eq!(read_time("wl-paste", true, long), long);
        assert_eq!(read_time("xclip", false, long), long);
        assert_eq!(read_time("wl-paste", false, short), short);
    }

    /// In tmux the passthrough form (needs `allow-passthrough`) is followed
    /// by the plain one (needs `set-clipboard on`): whichever the user has
    /// turned on gets the text.
    #[test]
    fn emit_sends_both_forms_in_tmux_and_one_outside() {
        assert_eq!(emit(b"foo", Wrap::Plain).unwrap(), b"\x1b]52;c;Zm9v\x07");
        assert_eq!(
            emit(b"foo", Wrap::Tmux).unwrap(),
            b"\x1bPtmux;\x1b\x1b]52;c;Zm9v\x07\x1b\\\x1b]52;c;Zm9v\x07"
        );
        assert_eq!(emit(&vec![b'a'; 56245], Wrap::Tmux), Err(TooLarge));
    }

    #[test]
    fn stdin_encoding_per_command() {
        assert_eq!(encode_stdin(Encoding::Utf8, "한"), "한".as_bytes());
        // U+D55C, little endian. No BOM: clip.exe keeps it as a first
        // character U+FEFF (seen with Get-Clipboard on Windows 11)
        assert_eq!(
            encode_stdin(Encoding::Utf16Le, "/한a"),
            vec![0x2F, 0x00, 0x5C, 0xD5, 0x61, 0x00]
        );
        // outside the BMP: a surrogate pair
        assert_eq!(
            encode_stdin(Encoding::Utf16Le, "😀"),
            vec![0x3D, 0xD8, 0x00, 0xDE]
        );
        assert_eq!(encode_stdin(Encoding::Utf16Le, ""), Vec::<u8>::new());
    }

    #[test]
    fn on_path_finds_files_only_in_the_listed_folders() {
        let t = tempfile::tempdir().unwrap();
        std::fs::write(t.path().join("xclip"), "").unwrap();
        std::fs::create_dir(t.path().join("xsel")).unwrap();
        let p = std::env::join_paths([Path::new("/nonexistent-hdir"), t.path()]).unwrap();
        assert!(on_path("xclip", Some(&p)));
        assert!(!on_path("xsel", Some(&p)), "a folder is not a program");
        assert!(!on_path("wl-copy", Some(&p)));
        assert!(!on_path("xclip", None));
    }

    #[test]
    fn paths_join_with_newlines_and_keep_spaces_hangul_and_quotes() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(join_paths(&[]), Ok(String::new()));
        assert_eq!(
            join_paths(&[p("/a b/한글'\".txt"), p("/c")]),
            Ok("/a b/한글'\".txt\n/c".to_string())
        );
    }

    #[test]
    fn control_characters_reject_everything() {
        let p = |s: &str| PathBuf::from(s);
        for bad in ["/a\nb", "/a\rb", "/a\tb", "/a\x1bb", "/a\x00b", "/a\x7fb"] {
            assert_eq!(
                join_paths(&[p("/ok"), p(bad)]),
                Err(BadPath::Control),
                "{bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_names_are_rejected() {
        use std::os::unix::ffi::OsStrExt;
        let bad = PathBuf::from(OsStr::from_bytes(b"/a/\xff\xfe"));
        assert_eq!(
            join_paths(&[PathBuf::from("/ok"), bad]),
            Err(BadPath::NotUtf8)
        );
    }

    #[test]
    fn full_path_joins_remote_with_slash_even_for_the_root() {
        let j = |c: &str, n: &str, r| full_path(Path::new(c), OsStr::new(n), r);
        assert_eq!(j("/srv/a", "x y", true), PathBuf::from("/srv/a/x y"));
        assert_eq!(j("/", "x", true), PathBuf::from("/x"));
        assert_eq!(j("/srv/a/", "x", true), PathBuf::from("/srv/a/x"));
        assert_eq!(j("/tmp", "x", false), Path::new("/tmp").join("x"));
    }

    #[cfg(unix)]
    #[test]
    fn real_runner_pipes_stdin_reports_failure_and_times_out() {
        // The programs are fixed test fixtures, so the shell is fine here.
        let cmd = |args: &'static [&'static str]| OsCommand {
            program: "sh",
            args,
            encoding: Encoding::Utf8,
            env: &[],
            unset: &[],
        };
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("out");
        let script: &'static str = Box::leak(format!("cat > '{}'", out.display()).into_boxed_str());
        let r = RealRunner {
            timeout: Duration::from_secs(5),
        };
        r.run(&cmd(Box::leak(Box::new(["-c", script]))), "한글\n".into())
            .unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "한글\n");
        assert!(r.run(&cmd(&["-c", "exit 3"]), Vec::new()).is_err());
        // the command's own environment reaches the child
        let seen = t.path().join("env");
        let script: &'static str = Box::leak(
            format!(
                "printf %s \"$HDIR_T_SET:${{HDIR_T_GONE-unset}}:${{PATH:+path}}\" > '{}'",
                seen.display()
            )
            .into_boxed_str(),
        );
        let with_env = OsCommand {
            program: "sh",
            args: Box::leak(Box::new(["-c", script])),
            encoding: Encoding::Utf8,
            env: &[("HDIR_T_SET", "yes"), ("HDIR_T_GONE", "x")],
            unset: &["HDIR_T_GONE"],
        };
        r.run(&with_env, Vec::new()).unwrap();
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "yes:unset:path");
        let slow = RealRunner {
            timeout: Duration::from_millis(100),
        };
        let start = Instant::now();
        let e = slow.run(&cmd(&["-c", "sleep 5"]), Vec::new()).unwrap_err();
        assert!(e.contains("timeout"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(3));
        let long = RealRunner {
            timeout: Duration::from_secs(60),
        };
        let start = Instant::now();
        let e = long.run_soon(&cmd(&["-c", "exec sleep 50"]), Vec::new());
        assert!(e.unwrap_err().contains("timeout"));
        assert!(start.elapsed() < Duration::from_secs(30));
        assert!(
            RealRunner {
                timeout: Duration::from_secs(1)
            }
            .run(
                &OsCommand {
                    program: "hdir-no-such-program",
                    args: &[],
                    encoding: Encoding::Utf8,
                    env: &[],
                    unset: &[],
                },
                Vec::new()
            )
            .is_err()
        );
    }

    // None of these runs clip.exe: the clipboard of whoever runs the tests
    // stays as it is.
    #[cfg(windows)]
    fn windows_cmd(program: &'static str, args: &'static [&'static str]) -> OsCommand {
        OsCommand {
            program,
            args,
            encoding: Encoding::Utf16Le,
            env: &[],
            unset: &[],
        }
    }

    #[cfg(windows)]
    #[test]
    fn real_runner_on_windows_pipes_every_byte_and_sets_the_environment() {
        let t = tempfile::tempdir().unwrap();
        let leak = |name: &str| -> &'static str {
            Box::leak(
                t.path()
                    .join(name)
                    .to_str()
                    .unwrap()
                    .to_owned()
                    .into_boxed_str(),
            )
        };
        let (out, seen) = (leak("out"), leak("env"));
        // the paths go by the environment: nothing to quote
        let cmd = OsCommand {
            env: Box::leak(Box::new([
                ("HDIR_T_OUT", out),
                ("HDIR_T_SEEN", seen),
                ("HDIR_T_SET", "yes"),
                ("HDIR_T_GONE", "x"),
            ])),
            unset: &["HDIR_T_GONE"],
            ..windows_cmd(
                "powershell.exe",
                &[
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "$ErrorActionPreference = 'Stop'; \
                     $f = [IO.File]::Create($env:HDIR_T_OUT); \
                     [Console]::OpenStandardInput().CopyTo($f); $f.Close(); \
                     $e = $env:HDIR_T_SET + ':' + (Test-Path Env:HDIR_T_GONE) + ':' + (Test-Path Env:PATH); \
                     [IO.File]::WriteAllText($env:HDIR_T_SEEN, $e)",
                ],
            )
        };
        // what clip.exe would get (with bytes a text tool would change), and
        // more than a pipe holds at once
        let text = "한글 a.txt\r\n😀\n\u{1a}".repeat(20_000);
        let bytes = encode_stdin(Encoding::Utf16Le, &text);
        // PowerShell starts slowly on a busy machine
        let r = RealRunner {
            timeout: Duration::from_secs(120),
        };
        r.run(&cmd, bytes.clone()).unwrap();
        // (no assert_eq: it would print them all)
        assert!(std::fs::read(out).unwrap() == bytes, "changed on the way");
        assert_eq!(std::fs::read_to_string(seen).unwrap(), "yes:False:True");
    }

    #[cfg(windows)]
    #[test]
    fn real_runner_on_windows_reports_a_failure_and_a_missing_program() {
        let r = RealRunner {
            timeout: Duration::from_secs(60),
        };
        r.run(&windows_cmd("cmd.exe", &["/d", "/c", "exit 0"]), Vec::new())
            .unwrap();
        let e = r
            .run(&windows_cmd("cmd.exe", &["/d", "/c", "exit 3"]), Vec::new())
            .unwrap_err();
        assert!(e.starts_with("cmd.exe: ") && e.contains('3'), "{e}");
        let e = r
            .run(&windows_cmd("hdir-no-such-program", &[]), Vec::new())
            .unwrap_err();
        assert!(e.starts_with("hdir-no-such-program: "), "{e}");
    }

    #[cfg(windows)]
    #[test]
    fn real_runner_on_windows_stops_a_command_that_neither_reads_nor_ends() {
        let r = RealRunner {
            timeout: Duration::from_millis(100),
        };
        let start = Instant::now();
        // about 60 s, and more input than the pipe holds
        let e = r
            .run(
                &windows_cmd("ping.exe", &["-n", "60", "127.0.0.1"]),
                vec![b'x'; 1 << 20],
            )
            .unwrap_err();
        assert!(e.contains("timeout"), "{e}");
        assert!(start.elapsed() < Duration::from_secs(30), "stopped early");
    }

    #[cfg(windows)]
    #[test]
    fn alias202_copied_paths_are_plain_unless_the_name_needs_the_exact_form() {
        let p = |cwd: &str, name: &str| full_path(Path::new(cwd), OsStr::new(name), false);
        assert_eq!(
            p(r"C:\x y", "한글 a.txt"),
            PathBuf::from(r"C:\x y\한글 a.txt")
        );
        assert_eq!(p(r"C:\x", "a.txt."), PathBuf::from(r"\\?\C:\x\a.txt."));
        assert_eq!(p(r"C:\x", "foo "), PathBuf::from(r"\\?\C:\x\foo "));
        // inside such a folder the panel's own cwd is already exact
        assert_eq!(
            p(r"\\?\C:\x\foo.", "in"),
            PathBuf::from(r"\\?\C:\x\foo.\in")
        );
        // a remote path is never touched
        assert_eq!(
            full_path(Path::new("/srv/foo."), OsStr::new("a."), true),
            PathBuf::from("/srv/foo./a.")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn alias202_copied_paths_keep_these_names_as_they_are_elsewhere() {
        assert_eq!(
            full_path(Path::new("/x"), OsStr::new("a.txt."), false),
            PathBuf::from("/x/a.txt.")
        );
    }

    #[test]
    fn format_path_variants_local_and_remote() {
        // Absolute (local)
        assert_eq!(
            format_path(
                Path::new("/repo/src"),
                OsStr::new("main.rs"),
                PathFormat::Absolute,
                None,
                None,
            ),
            Ok(Path::new("/repo/src")
                .join("main.rs")
                .to_string_lossy()
                .into_owned())
        );

        // Relative to project root
        let rel = format_path(
            Path::new("/repo/src/sub"),
            OsStr::new("lib.rs"),
            PathFormat::Relative,
            Some(Path::new("/repo")),
            None,
        )
        .unwrap();
        assert_eq!(
            rel,
            Path::new("src")
                .join("sub")
                .join("lib.rs")
                .to_string_lossy()
        );

        // Relative when base is not a prefix falls back to the file name
        assert_eq!(
            format_path(
                Path::new("/other/dir"),
                OsStr::new("file.txt"),
                PathFormat::Relative,
                Some(Path::new("/repo")),
                None,
            ),
            Ok("file.txt".to_string())
        );

        // Relative with no base falls back to the file name
        assert_eq!(
            format_path(
                Path::new("/other/dir"),
                OsStr::new("한글 파일.txt"),
                PathFormat::Relative,
                None,
                None,
            ),
            Ok("한글 파일.txt".to_string())
        );

        // Name only
        assert_eq!(
            format_path(
                Path::new("/srv/app"),
                OsStr::new("config.toml"),
                PathFormat::Name,
                None,
                Some("web"),
            ),
            Ok("config.toml".to_string())
        );

        // Remote host:/path (always joined with `/`)
        assert_eq!(
            format_path(
                Path::new("/srv/app"),
                OsStr::new("a b.log"),
                PathFormat::Remote,
                None,
                Some("web"),
            ),
            Ok("web:/srv/app/a b.log".to_string())
        );
        assert_eq!(
            format_path(
                Path::new("/"),
                OsStr::new("etc"),
                PathFormat::Remote,
                None,
                Some("prod"),
            ),
            Ok("prod:/etc".to_string())
        );
        // Remote format without a host falls back to the full path
        assert_eq!(
            format_path(
                Path::new("/tmp"),
                OsStr::new("x.txt"),
                PathFormat::Remote,
                None,
                None,
            ),
            Ok(Path::new("/tmp")
                .join("x.txt")
                .to_string_lossy()
                .into_owned())
        );
    }

    #[test]
    fn format_path_rejects_control_characters() {
        for fmt in [
            PathFormat::Absolute,
            PathFormat::Relative,
            PathFormat::Name,
            PathFormat::Remote,
        ] {
            assert_eq!(
                format_path(
                    Path::new("/tmp"),
                    OsStr::new("bad\nname"),
                    fmt,
                    Some(Path::new("/tmp")),
                    Some("web"),
                ),
                Err(BadPath::Control),
                "{fmt:?}"
            );
        }
    }

    #[test]
    fn format_many_joins_with_newline_or_space_and_rejects_control() {
        let items = vec!["a.rs".to_string(), "src/b.rs".to_string()];
        assert_eq!(format_many(&[], JoinSep::Newline), Ok(String::new()));
        assert_eq!(
            format_many(&items, JoinSep::Newline),
            Ok("a.rs\nsrc/b.rs".to_string())
        );
        assert_eq!(
            format_many(&items, JoinSep::Space),
            Ok("a.rs src/b.rs".to_string())
        );
        // Space join quotes names with spaces or quotes
        let spaced = vec!["a.rs".to_string(), "my file's.txt".to_string()];
        let want = if cfg!(windows) {
            "a.rs 'my file''s.txt'"
        } else {
            "a.rs 'my file'\\''s.txt'"
        };
        assert_eq!(format_many(&spaced, JoinSep::Space), Ok(want.to_string()));
        assert_eq!(
            format_many(&["ok".to_string(), "bad\tname".to_string()], JoinSep::Space),
            Err(BadPath::Control)
        );
        assert_eq!(
            format_many(
                &["ok".to_string(), "a\u{202E}b.txt".to_string()],
                JoinSep::Newline
            ),
            Err(BadPath::Control)
        );
    }

    #[test]
    fn quote_for_shell_unix_and_windows() {
        assert_eq!(quote_for_shell("src/main.rs", false), "src/main.rs");
        assert_eq!(quote_for_shell("a\\b", false), "'a\\b'");
        assert_eq!(quote_for_shell("a\\b", true), "a\\b");
        assert_eq!(quote_for_shell("a b'c.txt", false), "'a b'\\''c.txt'");
        assert_eq!(quote_for_shell("a b'c.txt", true), "'a b''c.txt'");
        assert_eq!(quote_for_shell("", false), "''");
        assert_eq!(quote_for_shell("", true), "''");
        assert_eq!(quote_for_shell("-rf", false), "'-rf'");
        assert_eq!(quote_for_shell("$HOME", false), "'$HOME'");
        assert_eq!(quote_for_shell("`id`", false), "'`id`'");
        // PowerShell smart/curly single quotes must be doubled too
        for q in ['\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'] {
            let input = format!("x{q};calc;{q}z");
            let want = format!("'x{q}{q};calc;{q}{q}z'");
            assert_eq!(quote_for_shell(&input, true), want, "U+{:04X}", q as u32);
        }
    }

    #[test]
    fn project_root_finds_git_dir_or_file() {
        let t = tempfile::tempdir().unwrap();
        let nested = t.path().join("a").join("b");
        std::fs::create_dir_all(&nested).unwrap();
        // No .git inside temp tree: either None or an ancestor above temp
        let before = project_root(&nested);
        assert!(before.as_deref() != Some(t.path()));

        // .git directory
        std::fs::create_dir(t.path().join(".git")).unwrap();
        assert_eq!(project_root(&nested), Some(t.path().to_path_buf()));

        // .git file (worktree)
        let wt = tempfile::tempdir().unwrap();
        let wt_sub = wt.path().join("sub");
        std::fs::create_dir_all(&wt_sub).unwrap();
        std::fs::write(wt.path().join(".git"), "gitdir: /somewhere").unwrap();
        assert_eq!(project_root(&wt_sub), Some(wt.path().to_path_buf()));
    }
}
