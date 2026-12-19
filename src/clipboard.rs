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

/// The command for `platform`; `have` says whether a program is installed.
/// On Linux a tool counts only with its display (`wayland`, `x11`): without
/// one it is installed but can only fail.
pub fn os_command(
    platform: Platform,
    wayland: bool,
    x11: bool,
    have: impl Fn(&str) -> bool,
) -> Option<OsCommand> {
    let utf8 = |program, args| OsCommand {
        program,
        args,
        encoding: Encoding::Utf8,
        env: &[],
        unset: &[],
    };
    match platform {
        // pbcopy decodes stdin by the locale; with none (launchd, `env -i`)
        // Hangul turns into mojibake, and LC_ALL would win over LC_CTYPE.
        Platform::Mac => have("pbcopy").then_some(OsCommand {
            program: "pbcopy",
            args: &[],
            encoding: Encoding::Utf8,
            env: &[("LC_CTYPE", "UTF-8")],
            unset: &["LC_ALL"],
        }),
        Platform::Windows => have("clip.exe").then_some(OsCommand {
            program: "clip.exe",
            args: &[],
            encoding: Encoding::Utf16Le,
            env: &[],
            unset: &[],
        }),
        Platform::Linux => {
            if wayland && have("wl-copy") {
                Some(utf8("wl-copy", &[]))
            } else if x11 && have("xclip") {
                Some(utf8("xclip", &["-selection", "clipboard"]))
            } else if x11 && have("xsel") {
                Some(utf8("xsel", &["--clipboard", "--input"]))
            } else {
                None
            }
        }
    }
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipEnv {
    /// hdir itself runs inside an SSH session.
    pub ssh: bool,
    pub tmux: bool,
    pub os: Option<OsCommand>,
}

impl ClipEnv {
    pub fn detect() -> Self {
        let set = |k| std::env::var_os(k).is_some_and(|v| !v.is_empty());
        let platform = Platform::current();
        let path = std::env::var_os("PATH");
        ClipEnv {
            ssh: set("SSH_TTY") || set("SSH_CONNECTION"),
            tmux: set("TMUX"),
            os: os_command(platform, set("WAYLAND_DISPLAY"), set("DISPLAY"), |p| {
                on_path(p, path.as_deref())
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    Osc52(Wrap),
    Os(OsCommand),
    /// `off` (or `auto` with nothing else) and no OS command.
    Unavailable,
}

pub fn decide(mode: Mode, env: &ClipEnv) -> Method {
    let wrap = if env.tmux { Wrap::Tmux } else { Wrap::Plain };
    let os = || env.os.clone().map_or(Method::Unavailable, Method::Os);
    match mode {
        Mode::Off => os(),
        Mode::Osc52 => Method::Osc52(wrap),
        Mode::Auto if env.ssh => Method::Osc52(wrap),
        Mode::Auto => match env.os.clone() {
            Some(c) => Method::Os(c),
            None => Method::Osc52(wrap),
        },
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

/// The paths joined by newlines. One bad path rejects them all.
pub fn join_paths(paths: &[PathBuf]) -> Result<String, BadPath> {
    let mut out = String::new();
    for (i, p) in paths.iter().enumerate() {
        let s = p.to_str().ok_or(BadPath::NotUtf8)?;
        if s.chars().any(|c| c.is_control()) {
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
}

/// Spawns the command directly (no shell), stdout/stderr discarded.
pub struct RealRunner {
    pub timeout: Duration,
}

impl ClipRunner for RealRunner {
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
        os_command(Platform::Mac, false, false, |_| true).unwrap()
    }

    #[test]
    fn method_table() {
        let mut rows = 0;
        for mode in [Mode::Auto, Mode::Osc52, Mode::Off] {
            for ssh in [false, true] {
                for tmux in [false, true] {
                    for os in [None, Some(pbcopy())] {
                        let env = ClipEnv {
                            ssh,
                            tmux,
                            os: os.clone(),
                        };
                        let wrap = if tmux { Wrap::Tmux } else { Wrap::Plain };
                        let want = match (mode, ssh, &os) {
                            (Mode::Off, _, None) => Method::Unavailable,
                            (Mode::Off, _, Some(c)) => Method::Os(c.clone()),
                            (Mode::Osc52, _, _) => Method::Osc52(wrap),
                            (Mode::Auto, true, _) => Method::Osc52(wrap),
                            (Mode::Auto, false, Some(c)) => Method::Os(c.clone()),
                            (Mode::Auto, false, None) => Method::Osc52(wrap),
                        };
                        assert_eq!(decide(mode, &env), want, "{mode:?} ssh={ssh} tmux={tmux}");
                        rows += 1;
                    }
                }
            }
        }
        assert_eq!(rows, 24);
    }

    #[test]
    fn os_commands_per_platform() {
        let all = |_: &str| true;
        let c = os_command(Platform::Mac, false, false, all).unwrap();
        assert_eq!(
            (c.program, c.args, c.encoding),
            ("pbcopy", &[][..], Encoding::Utf8)
        );
        // pbcopy reads stdin by the locale: without one Hangul comes out as
        // mojibake, and LC_ALL would win over LC_CTYPE
        assert_eq!(c.env, &[("LC_CTYPE", "UTF-8")][..]);
        assert_eq!(c.unset, &["LC_ALL"][..]);
        let c = os_command(Platform::Windows, false, false, all).unwrap();
        assert_eq!((c.program, c.encoding), ("clip.exe", Encoding::Utf16Le));
        assert!(c.env.is_empty() && c.unset.is_empty());
        let c = os_command(Platform::Linux, true, true, all).unwrap();
        assert_eq!(c.program, "wl-copy");
        let c = os_command(Platform::Linux, false, true, all).unwrap();
        assert_eq!(
            (c.program, c.args),
            ("xclip", &["-selection", "clipboard"][..])
        );
        let c = os_command(Platform::Linux, true, true, |p| p != "wl-copy").unwrap();
        assert_eq!(c.program, "xclip", "wayland without wl-copy");
        let c = os_command(Platform::Linux, false, true, |p| p == "xsel").unwrap();
        assert_eq!(
            (c.program, c.args),
            ("xsel", &["--clipboard", "--input"][..])
        );
        assert_eq!(os_command(Platform::Linux, false, true, |_| false), None);
        assert_eq!(os_command(Platform::Mac, false, false, |_| false), None);
        assert_eq!(os_command(Platform::Windows, false, false, |_| false), None);
    }

    /// A console or a bare tmux has no display: xclip is installed but can
    /// only fail there, so it is not a clipboard.
    #[test]
    fn linux_without_a_display_has_no_os_command() {
        let all = |_: &str| true;
        assert_eq!(os_command(Platform::Linux, false, false, all), None);
        // wayland only: wl-copy, never the X11 tools
        assert_eq!(
            os_command(Platform::Linux, true, false, |p| p != "wl-copy"),
            None
        );
        assert_eq!(
            os_command(Platform::Linux, true, false, all)
                .unwrap()
                .program,
            "wl-copy"
        );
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
}
