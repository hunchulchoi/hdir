//! Running external programs for extension associations: an injectable
//! launcher so tests never spawn real programs.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

/// Operating system used to pick a default terminal command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetOs {
    Mac,
    Linux,
    Windows,
}

impl TargetOs {
    pub fn current() -> Self {
        if cfg!(windows) {
            TargetOs::Windows
        } else if cfg!(target_os = "macos") {
            TargetOs::Mac
        } else {
            TargetOs::Linux
        }
    }
}

/// First GUI IDE found on `PATH` for `os` (checks `.cmd` shims on Windows).
pub fn find_default_ide_for(os: TargetOs, have: impl Fn(&str) -> bool) -> Option<&'static str> {
    let candidates: &[&'static str] = match os {
        TargetOs::Windows => &["code.cmd", "code", "cursor.cmd", "cursor", "zed", "subl"],
        TargetOs::Mac | TargetOs::Linux => &["code", "cursor", "zed", "subl"],
    };
    candidates.iter().copied().find(|p| have(p))
}

/// First GUI IDE found on `PATH` for the current OS.
pub fn find_default_ide(have: impl Fn(&str) -> bool) -> Option<&'static str> {
    find_default_ide_for(TargetOs::current(), have)
}

fn substitute_dir_in_token(tok: &str, dir: &Path) -> (OsString, bool) {
    let mut parts = tok.split("{dir}");
    let Some(first) = parts.next() else {
        return (OsString::new(), false);
    };
    let mut out = OsString::from(first);
    let mut replaced = false;
    for part in parts {
        out.push(dir.as_os_str());
        out.push(part);
        replaced = true;
    }
    (out, replaced)
}

fn split_cmd_tokens(cmd: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    for c in cmd.chars() {
        match quote {
            Some(q) if c == q => {
                quote = None;
            }
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                in_token = true;
            }
            None if c.is_ascii_whitespace() => {
                if in_token {
                    tokens.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            None => {
                cur.push(c);
                in_token = true;
            }
        }
    }
    if in_token {
        tokens.push(cur);
    }
    tokens
}

fn is_windows_shell_or_shim(prog: &str) -> bool {
    let lower = prog.to_ascii_lowercase();
    let base = lower.rsplit(['\\', '/']).next().unwrap_or(&lower);
    matches!(
        base,
        "cmd" | "cmd.exe" | "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
    ) || base.ends_with(".cmd")
        || base.ends_with(".bat")
}

fn split_program_with_dir(cmd: &str, dir: &Path) -> Result<Vec<OsString>, String> {
    let tokens = split_cmd_tokens(cmd);
    if tokens.is_empty() {
        return Err(crate::i18n::t("빈 명령", "Empty command").to_string());
    }
    let mut replaced = false;
    let mut argv: Vec<OsString> = tokens
        .into_iter()
        .map(|tok| {
            let (piece, did) = substitute_dir_in_token(&tok, dir);
            replaced |= did;
            piece
        })
        .collect();
    if !replaced {
        argv.push(dir.as_os_str().to_owned());
    }
    Ok(argv)
}

/// Build argv to open `dir` in `program` for `os` (e.g. `"code"` or `"cursor --reuse-window"`).
/// On Windows, shells (`cmd`, `powershell`, `pwsh`) and `.cmd`/`.bat` shims receive `.` instead
/// of `dir` so metacharacters in folder names can never be injected; `spawn_detached` sets `current_dir`.
pub fn ide_argv_for(os: TargetOs, program: &str, dir: &Path) -> Result<Vec<OsString>, String> {
    let tokens = split_cmd_tokens(program);
    let Some(first) = tokens.first() else {
        return Err(crate::i18n::t("빈 명령", "Empty command").to_string());
    };
    if os == TargetOs::Windows && is_windows_shell_or_shim(first) {
        return split_program_with_dir(program, Path::new("."));
    }
    split_program_with_dir(program, dir)
}

/// Build argv to open `dir` in `program` for the current OS.
pub fn ide_argv(program: &str, dir: &Path) -> Result<Vec<OsString>, String> {
    ide_argv_for(TargetOs::current(), program, dir)
}

/// Build argv to open an `http://` or `https://` URL in the default browser
/// for `os`. Rejects other schemes and URLs containing whitespace or control
/// characters.
pub fn url_opener_argv_for(os: TargetOs, url: &str) -> Result<Vec<OsString>, String> {
    let valid_scheme = url.starts_with("https://") || url.starts_with("http://");
    if !valid_scheme || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(crate::i18n::t("잘못된 URL", "Invalid URL").to_string());
    }
    let arg = OsString::from(url);
    Ok(match os {
        TargetOs::Mac => vec![OsString::from("open"), arg],
        TargetOs::Linux => vec![OsString::from("xdg-open"), arg],
        TargetOs::Windows => vec![
            OsString::from("rundll32.exe"),
            OsString::from("url.dll,FileProtocolHandler"),
            arg,
        ],
    })
}

/// Build argv to open an `http://` or `https://` URL in the default browser
/// for the current OS.
pub fn url_opener_argv(url: &str) -> Result<Vec<OsString>, String> {
    url_opener_argv_for(TargetOs::current(), url)
}

/// Opens a PowerShell in a window of its own, in the current folder of the
/// process. (Not `Start-Process`: it reads a `[` in the folder as a pattern,
/// and so does the new one unless it is told, measured.)
const IN_POWERSHELL: &str = r"[Diagnostics.Process]::Start($PSHOME+'\powershell.exe','-NoExit -Command Set-Location -LiteralPath ([Environment]::CurrentDirectory)')";

/// `\\server\share`, in any spelling, on every system.
fn is_network(dir: &Path) -> bool {
    let dir = dir.to_string_lossy().replace('/', r"\");
    match dir.strip_prefix(r"\\?\").or(dir.strip_prefix(r"\\.\")) {
        Some(rest) => (rest.get(..4)).is_some_and(|p| p.eq_ignore_ascii_case(r"UNC\")),
        None => dir.starts_with(r"\\"),
    }
}

/// A folder named by its volume (`\\?\Volume{…}\`), which cmd takes for a
/// network folder too.
fn is_volume(dir: &Path) -> bool {
    let dir = dir.to_string_lossy().replace('/', r"\");
    let rest = dir.strip_prefix(r"\\?\").or(dir.strip_prefix(r"\\.\"));
    let start = rest.and_then(|rest| rest.get(..7));
    start.is_some_and(|start| start.eq_ignore_ascii_case("Volume{"))
}

/// `\\?\X:\rest` and `\\.\X:\rest` as `X:\rest`; any other path as it is.
/// cmd takes the long forms for a network folder and goes to `C:\Windows`.
/// A path with a name ending in a dot or space stays: its plain form would be
/// read as another folder.
fn plain_disk(dir: &Path) -> &Path {
    let bytes = dir.as_os_str().as_encoded_bytes();
    match bytes {
        [
            b'\\' | b'/',
            b'\\' | b'/',
            b'?' | b'.',
            b'\\' | b'/',
            drive,
            b':',
            b'\\' | b'/',
            ..,
        ] if drive.is_ascii_alphabetic() && !crate::platform::has_alias_part(dir) => {
            // SAFETY: cut right after four ASCII bytes of an `OsStr`
            Path::new(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&bytes[4..]) })
        }
        _ => dir,
    }
}

/// The options of `wt` that say how the tab opens, not what runs in it nor
/// where; and those of them with a value after them.
const WT_FLAGS: [&str; 20] = [
    "nt",
    "new-tab",
    "sp",
    "split-pane",
    "-M",
    "--maximized",
    "-F",
    "--fullscreen",
    "-f",
    "--focus",
    "-H",
    "-V",
    "--suppressApplicationTitle",
    "--useApplicationTitle",
    "--vertical",
    "--horizontal",
    "-D",
    "--duplicate",
    "--inheritEnvironment",
    "--reloadEnvironment",
];
const WT_VALUES: [&str; 10] = [
    "-w",
    "--window",
    "-p",
    "--profile",
    "--title",
    "--tabColor",
    "--colorScheme",
    "--pos",
    "-s",
    "--size",
];

/// The `terminal` of the settings, when it is Windows Terminal: it reads a
/// folder at the end as the command to run. (Its current folder is `dir`.)
fn wt_of_user(cmd: &str, dir: &Path) -> Option<Result<Vec<OsString>, String>> {
    let tokens = split_cmd_tokens(cmd);
    let first = tokens.first()?;
    let name = first.rsplit(['\\', '/']).next().unwrap_or(first);
    if !["wt", "wt.exe"]
        .iter()
        .any(|wt| name.eq_ignore_ascii_case(wt))
    {
        return None;
    }
    // only options of its own, and whether one of them is the folder
    let (mut own, mut placed) = (true, false);
    let mut rest = tokens[1..].iter().map(String::as_str);
    while own && let Some(tok) = rest.next() {
        // `--title x` or `--title=x`
        let (name, joined) = match tok.split_once('=') {
            Some((name, _)) => (name, true),
            None => (tok, false),
        };
        let folder = ["-d", "--startingDirectory"].contains(&name);
        placed |= folder;
        let valued = folder || WT_VALUES.contains(&name);
        own = !joined && WT_FLAGS.contains(&tok) || valued && (joined || rest.next().is_some());
    }
    if own && !tokens.iter().any(|tok| tok.contains("{dir}")) {
        let mut argv: Vec<OsString> = tokens.into_iter().map(OsString::from).collect();
        if !placed {
            argv.extend(["-d", "."].map(OsString::from));
        }
        return Some(Ok(argv));
    }
    // the user says where it goes, or there is a command that takes it last.
    // A `;` is the end of a command to wt, but for `\;` (measured)
    let dir = match dir.to_str() {
        Some(dir) => Path::new(&dir.replace(';', r"\;")).to_path_buf(),
        None => dir.to_path_buf(),
    };
    Some(split_program_with_dir(cmd, &dir))
}

/// How a new terminal window is started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalLaunch {
    /// A program that opens the window, argv with the program first.
    Argv(Vec<OsString>),
    /// `program` itself in a console window of its own, in `dir`
    /// ([`Launcher::open_console`]).
    NewConsole { program: PathBuf, dir: PathBuf },
}

/// How to open a new terminal window at `dir` (started with `dir` as the
/// current folder). On Windows, neither `wt.exe` nor cmd receives `dir` as an
/// argument so `;`, `&`, `^`, `%` in folder names can never split or inject
/// commands.
///
/// cmd is started itself, by its whole path in `system_dir` (a bare name is
/// looked up in the current folder first), in a new console. Not through
/// `cmd /c start`: the cmd it opened on Windows 10 1809 said it was out of
/// memory (HDIR-460; the NUL standard handles of the one in between are the
/// suspected cause). `system_dir` is asked only for that.
pub fn terminal_launch(
    os: TargetOs,
    custom: Option<&str>,
    dir: &Path,
    have: impl Fn(&str) -> bool,
    system_dir: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<TerminalLaunch, String> {
    let custom = custom.map(str::trim).filter(|s| !s.is_empty());
    // cmd refuses to be in a network folder
    let cmd_can = || !is_network(dir) && !is_volume(dir);
    if os == TargetOs::Windows && custom.is_none() && !have("wt.exe") && cmd_can() {
        let program = system_dir()?.join("cmd.exe");
        let dir = plain_disk(dir).to_path_buf();
        return Ok(TerminalLaunch::NewConsole { program, dir });
    }
    terminal_argv(os, custom, dir, have).map(TerminalLaunch::Argv)
}

fn terminal_argv(
    os: TargetOs,
    custom: Option<&str>,
    dir: &Path,
    have: impl Fn(&str) -> bool,
) -> Result<Vec<OsString>, String> {
    if let Some(cmd) = custom {
        let wt = (os == TargetOs::Windows).then(|| wt_of_user(cmd, dir));
        return wt
            .flatten()
            .unwrap_or_else(|| split_program_with_dir(cmd, dir));
    }
    match os {
        TargetOs::Mac => Ok(vec![
            OsString::from("open"),
            OsString::from("-a"),
            OsString::from("Terminal"),
            dir.as_os_str().to_owned(),
        ]),
        TargetOs::Windows => {
            if have("wt.exe") {
                // (else it opens in the folder of its profile, measured)
                Ok(["wt.exe", "-d", "."].map(OsString::from).into())
            } else {
                // what is left is a folder cmd cannot be in ([`terminal_launch`])
                let argv = ["powershell.exe", "-NoProfile", "-Command", IN_POWERSHELL];
                Ok(argv.map(OsString::from).into())
            }
        }
        TargetOs::Linux => {
            let eq_arg = |prog: &str, prefix: &str| {
                let mut arg = OsString::from(prefix);
                arg.push(dir.as_os_str());
                vec![OsString::from(prog), arg]
            };
            if have("x-terminal-emulator") {
                Ok(vec![OsString::from("x-terminal-emulator")])
            } else if have("gnome-terminal") {
                Ok(eq_arg("gnome-terminal", "--working-directory="))
            } else if have("konsole") {
                Ok(vec![
                    OsString::from("konsole"),
                    OsString::from("--workdir"),
                    dir.as_os_str().to_owned(),
                ])
            } else if have("xfce4-terminal") {
                Ok(eq_arg("xfce4-terminal", "--working-directory="))
            } else if have("kitty") {
                Ok(vec![
                    OsString::from("kitty"),
                    OsString::from("--directory"),
                    dir.as_os_str().to_owned(),
                ])
            } else if have("alacritty") {
                Ok(vec![
                    OsString::from("alacritty"),
                    OsString::from("--working-directory"),
                    dir.as_os_str().to_owned(),
                ])
            } else if have("wezterm") {
                Ok(vec![
                    OsString::from("wezterm"),
                    OsString::from("start"),
                    OsString::from("--cwd"),
                    dir.as_os_str().to_owned(),
                ])
            } else if have("xterm") {
                Ok(vec![OsString::from("xterm")])
            } else {
                Err(crate::i18n::t(
                    "설치된 터미널 에뮬레이터를 찾을 수 없음 (config.toml의 terminal 설정 참고)",
                    "No terminal emulator found (see terminal setting in config.toml)",
                )
                .to_string())
            }
        }
    }
}

/// Prompt shown after a `wait` association finished.
pub fn press_any_key() -> &'static str {
    crate::i18n::t("계속하려면 아무 키나 누르세요", "Press any key to continue")
}

/// `Err` text of a failed run. [`exit_code_of`] reads it back in either
/// language, so a message made before a language switch still matches.
fn exit_code_msg(code: i32) -> String {
    crate::tr!("종료 코드 {code}", "Exit code {code}")
}

pub fn exit_code_of(msg: &str) -> Option<i32> {
    ["종료 코드 ", "Exit code "]
        .iter()
        .find_map(|p| msg.strip_prefix(p))
        .and_then(|c| c.parse().ok())
}

/// What [`Launcher::run`] gives for a program that ended with `code` (-1: by
/// a signal).
pub(crate) fn told(code: i32) -> Result<(), String> {
    match code {
        0 => Ok(()),
        -1 if cfg!(unix) => Err(killed_msg().to_string()),
        code => Err(exit_code_msg(code)),
    }
}

fn killed_msg() -> &'static str {
    crate::i18n::t("신호로 종료됨", "Killed by a signal")
}

/// Is `code` how a shell says it could not start the program it was given?
pub fn shell_could_not_start(code: i32) -> bool {
    cfg!(unix) && matches!(code, 126 | 127)
}

/// Was `error` of [`Launcher::run`] a program that never ran (not one that
/// ran and ended badly, or was broken off)?
pub fn did_not_start(error: &str) -> bool {
    match exit_code_of(error) {
        Some(code) => shell_could_not_start(code) || crate::assoc::guard_msg(code).is_some(),
        None => error != killed_msg(),
    }
}

/// Starts external programs. `Err` carries the user-facing reason.
pub trait Launcher: Send + Sync {
    /// Run `argv` (program first) in `cwd` with the terminal attached and wait
    /// for it. The caller has already left the TUI.
    fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String>;
    /// Start `argv` in `cwd` with null stdio and do not wait for it.
    fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String>;
    /// Like [`spawn_detached`](Self::spawn_detached); `on_exit` gets the exit
    /// code once the program has ended, on another thread. (A launcher that
    /// does not watch its programs never calls it.)
    fn spawn_watched(
        &self,
        argv: &[OsString],
        cwd: &Path,
        _on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
    ) -> Result<(), String> {
        self.spawn_detached(argv, cwd)
    }
    /// Start `program` in `cwd` in a console window of its own, which gives it
    /// its standard handles, and do not wait for it. Only Windows has such
    /// windows: elsewhere this is [`spawn_detached`](Self::spawn_detached).
    fn open_console(&self, program: &Path, cwd: &Path) -> Result<(), String> {
        self.spawn_detached(&[program.as_os_str().to_owned()], cwd)
    }
    /// Print [`press_any_key`] and block until a key is pressed.
    fn wait_key(&self);

    /// Like [`run`](Self::run) but reports the exit code instead of turning a
    /// non-zero code into an error. `Err` only when the program did not run.
    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        match self.run(argv, cwd) {
            Ok(()) => Ok(0),
            Err(e) => match exit_code_of(&e) {
                Some(code) => Ok(code),
                None => Err(e),
            },
        }
    }

    /// [`run_shell`](Self::run_shell) with `env` added to the program's
    /// environment. A launcher that does not take it runs without.
    fn run_shell_env(
        &self,
        argv: &[OsString],
        cwd: &Path,
        _env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        self.run_shell(argv, cwd)
    }

    /// [`run_shell_env`](Self::run_shell_env) with the variables `without`
    /// taken out of what the program gets from hdir.
    fn run_shell_env_without(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
        _without: &[&str],
    ) -> Result<i32, String> {
        self.run_shell_env(argv, cwd, env)
    }

    /// [`run_shell_env`](Self::run_shell_env) for the shell the person works
    /// in (HDIR-349), which may stop itself.
    fn run_subshell(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        self.run_shell_env(argv, cwd, env)
    }

    /// Print one line on the terminal a program is about to take over.
    fn say(&self, line: &str) {
        // `writeln!`, not `println!`: the terminal can be gone
        let _ = writeln!(std::io::stdout(), "{line}");
    }

    /// Whether Ctrl+C was pressed since the terminal was handed over: a
    /// program it stopped need not say so in its exit code.
    fn interrupted(&self) -> bool {
        false
    }

    /// Show `[exit code N]` plus the key prompt and wait for a key.
    fn wait_key_after(&self, _code: i32) {
        self.wait_key();
    }
}

/// Text printed before waiting for a key after a command line command.
pub fn exit_prompt(code: i32) -> String {
    format!("\r\n[{}] {}", exit_code_msg(code), press_any_key())
}

/// How long to wait before a shell that stopped `quick` times in a row is
/// continued again: not at all the first time, then longer, up to a second.
#[cfg(unix)]
fn stop_pause(quick: u32) -> Duration {
    match quick {
        0 => Duration::ZERO,
        n => Duration::from_millis(50u64 << (n - 1).min(5)).min(Duration::from_secs(1)),
    }
}

/// Wait for the child `pid` and continue it each time it stops
/// (`suspend -f`, `kill -STOP $$`): no shell above it could. Its group gets
/// the terminal back first. Gives the exit code, -1 for a signal.
#[cfg(unix)]
fn wait_resuming(pid: libc::pid_t) -> Result<i32, String> {
    wait_resuming_with(pid, |pid| {
        let mut status = 0;
        // SAFETY: waits for a child of ours that nothing else waits for
        if unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(status)
    })
}

/// [`wait_resuming`] with the wait given. A wait that fails leaves the child
/// running, not stopped.
#[cfg(unix)]
fn wait_resuming_with(
    pid: libc::pid_t,
    mut wait: impl FnMut(libc::pid_t) -> std::io::Result<libc::c_int>,
) -> Result<i32, String> {
    let mut quick = 0;
    let mut since = std::time::Instant::now();
    loop {
        let status = match wait(pid) {
            Ok(status) => status,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                // SAFETY: a child of ours; one already gone is no matter
                unsafe { libc::kill(pid, libc::SIGCONT) };
                return Err(e.to_string());
            }
        };
        if !libc::WIFSTOPPED(status) {
            return Ok(if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                -1
            });
        }
        std::thread::sleep(stop_pause(quick));
        quick = if since.elapsed() < Duration::from_secs(2) {
            quick + 1
        } else {
            0
        };
        since = std::time::Instant::now();
        crate::term::resume(pid);
    }
}

pub type SharedLauncher = Arc<dyn Launcher>;

/// The real launcher.
pub struct SystemLauncher;

pub fn system_launcher() -> SharedLauncher {
    Arc::new(SystemLauncher)
}

fn command(argv: &[OsString], cwd: &Path) -> Result<Command, String> {
    let (prog, args) = argv
        .split_first()
        .ok_or_else(|| crate::i18n::t("빈 명령", "Empty command"))?;
    let mut c = Command::new(prog);
    c.args(args).current_dir(cwd);
    Ok(c)
}

/// The folder of the programs of Windows (`C:\Windows\System32`); empty on
/// other systems, which start none from it.
pub fn system_dir() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
        let mut buf = [0u16; 260];
        // SAFETY: a buffer of the length that is given
        let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) };
        // 0: it failed; more than there is room for: nothing was written
        match buf.get(..len as usize) {
            Some(dir) if !dir.is_empty() => Ok(OsString::from_wide(dir).into()),
            _ => Err(crate::i18n::t(
                "Windows 시스템 폴더를 알 수 없음",
                "Cannot tell the Windows system folder",
            )
            .to_string()),
        }
    }
    #[cfg(not(windows))]
    Ok(PathBuf::new())
}

/// The command line of [`create_console_with`]: the program, then `args`, each
/// between quotes. None of them may hold a quote or end in a backslash.
#[cfg(any(windows, test))]
fn console_line(program: &Path, args: &[OsString]) -> OsString {
    let mut line = OsString::new();
    for word in std::iter::once(program.as_os_str()).chain(args.iter().map(OsString::as_os_str)) {
        if !line.is_empty() {
            line.push(" ");
        }
        line.push("\"");
        line.push(word);
        line.push("\"");
    }
    line
}

/// [`Launcher::open_console`]. Not through [`Command`]: std always hands its
/// program standard handles, and these are to be those of the new console.
#[cfg(windows)]
fn create_console(program: &Path, cwd: &Path) -> Result<(), String> {
    create_console_with(program, &[], cwd)
}

/// [`create_console`] with arguments, which only its test gives
/// ([`console_line`] says which it can).
#[cfg(windows)]
fn create_console_with(program: &Path, args: &[OsString], cwd: &Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CREATE_NEW_CONSOLE, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    let wide = |s: &std::ffi::OsStr| -> Result<Vec<u16>, String> {
        let mut w: Vec<u16> = s.encode_wide().collect();
        if w.contains(&0) {
            return Err(
                crate::i18n::t("경로에 NUL 문자가 있음", "The path has a NUL character")
                    .to_string(),
            );
        }
        w.push(0);
        Ok(w)
    };
    let application = wide(program.as_os_str())?;
    // the first word of the line is the program itself
    let mut line = wide(&console_line(program, args))?;
    let folder = wide(cwd.as_os_str())?;
    // no `STARTF_USESTDHANDLES`: no handles are named
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: the strings end in NUL and outlive the call, `line` may be
    // written to, and both structures are valid. No handle is inherited and
    // the environment is that of this process.
    let ok = unsafe {
        CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_CONSOLE,
            std::ptr::null(),
            folder.as_ptr(),
            &startup,
            &mut process,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // nobody waits for it
    // SAFETY: the two handles were just opened for us
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

/// What cmd.exe is given after its name for `[cmd, /C, line]`. It reads its
/// command line itself and knows no `\"`, which is how std would pass the
/// quotes of `line`: it is handed over as it is, between quotes that `/S`
/// takes off again.
pub fn cmd_tail(argv: &[OsString]) -> Option<OsString> {
    let [shell, flag, line] = argv else {
        return None;
    };
    if crate::cmdline::shell_kind(shell) != crate::cmdline::ShellKind::Cmd || flag != "/C" {
        return None;
    }
    let mut tail = OsString::from("/S /C \"");
    tail.push(line);
    tail.push("\"");
    Some(tail)
}

/// The process of a command line, as [`SystemLauncher`] starts it.
pub(crate) fn shell_command(argv: &[OsString], cwd: &Path) -> Result<Command, String> {
    #[cfg(windows)]
    if let Some(tail) = cmd_tail(argv) {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new(&argv[0]);
        c.raw_arg(tail).current_dir(cwd);
        return Ok(c);
    }
    command(argv, cwd)
}

impl Launcher for SystemLauncher {
    fn interrupted(&self) -> bool {
        crate::term::interrupted()
    }

    fn run(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        let status = command(argv, cwd)?.status().map_err(|e| e.to_string())?;
        told(status.code().unwrap_or(-1))
    }

    fn spawn_detached(&self, argv: &[OsString], cwd: &Path) -> Result<(), String> {
        self.spawn_watched(argv, cwd, Box::new(|_| ()))
    }

    #[cfg(windows)]
    fn open_console(&self, program: &Path, cwd: &Path) -> Result<(), String> {
        create_console(program, cwd)
    }

    fn spawn_watched(
        &self,
        argv: &[OsString],
        cwd: &Path,
        on_exit: Box<dyn FnOnce(Option<i32>) + Send>,
    ) -> Result<(), String> {
        let mut child = command(argv, cwd)?
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        // Reap it so a finished program does not linger as a zombie.
        std::thread::spawn(move || {
            on_exit(child.wait().ok().and_then(|s| s.code()));
        });
        Ok(())
    }

    fn run_shell(&self, argv: &[OsString], cwd: &Path) -> Result<i32, String> {
        let status = shell_command(argv, cwd)?
            .status()
            .map_err(|e| e.to_string())?;
        Ok(status.code().unwrap_or(-1))
    }

    fn run_shell_env(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        let status = command(argv, cwd)?
            .envs(env.iter().map(|(k, v)| (k, v)))
            .status()
            .map_err(|e| e.to_string())?;
        Ok(status.code().unwrap_or(-1))
    }

    fn run_shell_env_without(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
        without: &[&str],
    ) -> Result<i32, String> {
        let mut c = command(argv, cwd)?;
        c.envs(env.iter().map(|(k, v)| (k, v)));
        for name in without {
            c.env_remove(name);
        }
        let status = c.status().map_err(|e| e.to_string())?;
        Ok(status.code().unwrap_or(-1))
    }

    #[cfg(unix)]
    fn run_subshell(
        &self,
        argv: &[OsString],
        cwd: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<i32, String> {
        let child = command(argv, cwd)?
            .envs(env.iter().map(|(k, v)| (k, v)))
            .spawn()
            .map_err(|e| e.to_string())?;
        wait_resuming(child.id() as libc::pid_t)
    }

    fn wait_key(&self) {
        wait_for_key(&format!("\r\n{}", press_any_key()));
    }

    fn wait_key_after(&self, code: i32) {
        wait_for_key(&exit_prompt(code));
    }
}

fn wait_for_key(prompt: &str) {
    use ratatui::crossterm::event::{self, Event, KeyEventKind};
    use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
    if crate::ttyguard::abandoned() {
        return;
    }
    // `writeln!`, not `println!`: the terminal can be gone
    let mut out = std::io::stdout();
    let _ = write!(out, "{prompt}");
    let _ = out.flush();
    if enable_raw_mode().is_err() {
        return;
    }
    // waits in steps: a signal or a terminal that is gone ends it too
    while !crate::term::stop_requested() {
        match crate::ttyguard::poll(|| event::poll(Duration::from_millis(100))) {
            Ok(false) => {}
            Ok(true) => match event::read() {
                Ok(Event::Key(k)) if k.kind != KeyEventKind::Release => break,
                Ok(_) => {}
                Err(_) => break,
            },
            Err(_) => break,
        }
    }
    let _ = disable_raw_mode();
    let _ = writeln!(out);
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Vec<OsString> {
        ["/bin/sh", "-c", script].map(OsString::from).to_vec()
    }

    #[test]
    fn run_executes_in_cwd_and_reports_exit_code() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(
            SystemLauncher.run(&sh("echo ok > marker"), t.path()),
            Ok(())
        );
        assert_eq!(
            std::fs::read_to_string(t.path().join("marker")).unwrap(),
            "ok\n"
        );
        assert_eq!(
            SystemLauncher.run(&sh("exit 3"), t.path()),
            Err("종료 코드 3".to_string())
        );
    }

    #[test]
    fn cmd_gets_its_line_between_quotes_as_it_is() {
        let v = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            cmd_tail(&v(&["C:\\x\\cmd.exe", "/C", "type \"a b\""])),
            Some(OsString::from("/S /C \"type \"a b\"\""))
        );
        assert_eq!(cmd_tail(&v(&["pwsh", "/C", "x"])), None);
        assert_eq!(cmd_tail(&v(&["cmd", "/K", "x"])), None);
        assert_eq!(cmd_tail(&v(&["cmd", "/C", "x", "y"])), None);
    }

    #[test]
    fn run_shell_returns_the_exit_code() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(SystemLauncher.run_shell(&sh("exit 0"), t.path()), Ok(0));
        assert_eq!(SystemLauncher.run_shell(&sh("exit 7"), t.path()), Ok(7));
        let bad = [OsString::from("/nonexistent/prog-hdir")];
        assert!(SystemLauncher.run_shell(&bad, t.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn run_shell_env_hands_the_variables_to_the_program() {
        let t = tempfile::tempdir().unwrap();
        let env = [(OsString::from("HDIR_T"), OsString::from("한글 'x"))];
        let ok = sh("test \"$HDIR_T\" = \"한글 'x\"");
        assert_eq!(SystemLauncher.run_shell_env(&ok, t.path(), &env), Ok(0));
        assert_eq!(SystemLauncher.run_shell_env(&ok, t.path(), &[]), Ok(1));
    }

    #[cfg(unix)]
    #[test]
    fn run_shell_env_without_takes_out_what_hdir_has() {
        let t = tempfile::tempdir().unwrap();
        // (cargo gives it to every test)
        let ok = sh("test -z \"${CARGO_MANIFEST_DIR+set}\" && test \"$HDIR_T\" = x");
        let env = [(OsString::from("HDIR_T"), OsString::from("x"))];
        assert_eq!(SystemLauncher.run_shell_env(&ok, t.path(), &env), Ok(1));
        let got =
            SystemLauncher.run_shell_env_without(&ok, t.path(), &env, &["CARGO_MANIFEST_DIR"]);
        assert_eq!(got, Ok(0));
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_stops_itself_again_and_again_is_waited_for_with_a_pause() {
        use super::stop_pause;
        assert_eq!(stop_pause(0), Duration::ZERO);
        assert_eq!(stop_pause(1), Duration::from_millis(50));
        assert_eq!(stop_pause(2), Duration::from_millis(100));
        assert_eq!(stop_pause(100), Duration::from_secs(1));
    }

    /// A wait that fails must not leave a stopped shell stopped.
    #[cfg(unix)]
    #[test]
    fn a_child_is_continued_when_waiting_for_it_fails() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "kill -STOP $$; exit 7"])
            .spawn()
            .unwrap();
        let pid = child.id() as libc::pid_t;
        let mut status = 0;
        // SAFETY: waits for this test's own child to stop
        unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) };
        assert!(libc::WIFSTOPPED(status));
        let failed = super::wait_resuming_with(pid, |_| Err(std::io::Error::other("no wait")));
        assert_eq!(failed, Err("no wait".into()));
        let end = std::time::Instant::now() + Duration::from_secs(20);
        let ended = loop {
            if let Some(st) = child.try_wait().unwrap() {
                break st;
            }
            if std::time::Instant::now() > end {
                let _ = child.kill();
                panic!("still stopped");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(ended.code(), Some(7));
    }

    #[test]
    fn default_run_shell_env_is_run_shell() {
        struct R;
        impl Launcher for R {
            fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                Err("종료 코드 4".into())
            }
            fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                Ok(())
            }
            fn wait_key(&self) {}
        }
        let env = [(OsString::from("A"), OsString::from("b"))];
        assert_eq!(R.run_shell_env(&[], Path::new("/"), &env), Ok(4));
    }

    #[test]
    fn default_run_shell_maps_run_results() {
        struct R(Result<(), String>);
        impl Launcher for R {
            fn run(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                self.0.clone()
            }
            fn spawn_detached(&self, _: &[OsString], _: &Path) -> Result<(), String> {
                Ok(())
            }
            fn wait_key(&self) {}
        }
        let p = Path::new("/");
        assert_eq!(R(Ok(())).run_shell(&[], p), Ok(0));
        assert_eq!(R(Err("종료 코드 3".into())).run_shell(&[], p), Ok(3));
        assert_eq!(
            R(Err("No such file".into())).run_shell(&[], p),
            Err("No such file".to_string())
        );
    }

    #[test]
    fn exit_prompt_text_names_the_code() {
        assert_eq!(
            exit_prompt(2),
            "\r\n[종료 코드 2] 계속하려면 아무 키나 누르세요"
        );
    }

    #[test]
    fn spawn_detached_runs_and_missing_program_errors() {
        let t = tempfile::tempdir().unwrap();
        SystemLauncher
            .spawn_detached(&sh("echo bg > marker"), t.path())
            .unwrap();
        let start = std::time::Instant::now();
        while !t.path().join("marker").exists() {
            assert!(start.elapsed().as_secs() < 30, "detached run never wrote");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let bad = [OsString::from("/nonexistent/prog-hdir")];
        assert!(SystemLauncher.spawn_detached(&bad, t.path()).is_err());
        assert!(SystemLauncher.run(&bad, t.path()).is_err());
        assert!(SystemLauncher.run(&[], t.path()).is_err());
    }

    #[test]
    fn prompts_and_exit_codes_in_english() {
        crate::i18n::with_lang(crate::i18n::Lang::En, || {
            assert_eq!(
                exit_prompt(2),
                "\r\n[Exit code 2] Press any key to continue"
            );
            let t = tempfile::tempdir().unwrap();
            assert_eq!(
                SystemLauncher.run(&sh("exit 3"), t.path()),
                Err("Exit code 3".to_string())
            );
            assert_eq!(SystemLauncher.run_shell(&sh("exit 3"), t.path()), Ok(3));
        });
    }

    #[test]
    fn a_watched_program_reports_its_exit_code() {
        let t = tempfile::tempdir().unwrap();
        let missing = vec![OsString::from("hdir-no-such-program")];
        for (argv, want) in [(sh("exit 7"), Some(7)), (missing, None)] {
            let (tx, rx) = std::sync::mpsc::channel();
            let done = Box::new(move |c| tx.send(c).unwrap());
            let r = SystemLauncher.spawn_watched(&argv, t.path(), done);
            assert_eq!(r.is_ok(), want.is_some(), "{argv:?}: {r:?}");
            let got = rx.recv_timeout(std::time::Duration::from_secs(20)).ok();
            assert_eq!(got, want.map(Some), "{argv:?}");
        }
    }

    #[test]
    fn find_default_ide_picks_first_installed() {
        assert_eq!(find_default_ide(|_| true), Some("code"));
        assert_eq!(
            find_default_ide(|p| p == "cursor" || p == "zed"),
            Some("cursor")
        );
        assert_eq!(find_default_ide(|p| p == "zed"), Some("zed"));
        assert_eq!(find_default_ide(|p| p == "subl"), Some("subl"));
        assert_eq!(find_default_ide(|_| false), None);
    }
}

/// What is only put together, on every system.
#[cfg(test)]
mod argv_tests {
    use super::*;

    fn os_vec(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn ide_argv_builds_direct_args_and_rejects_empty() {
        let dir = Path::new("/tmp/한 글's \"dir\"");
        assert_eq!(
            ide_argv("code", dir),
            Ok(vec![OsString::from("code"), dir.as_os_str().to_owned()])
        );
        assert_eq!(
            ide_argv("cursor --reuse-window", dir),
            Ok(vec![
                OsString::from("cursor"),
                OsString::from("--reuse-window"),
                dir.as_os_str().to_owned()
            ])
        );
        assert!(ide_argv("", dir).is_err());
        assert!(ide_argv("   \t  ", dir).is_err());
        let win_evil = Path::new(r"C:\work\a&calc;^%PATH%");
        assert_eq!(
            ide_argv_for(TargetOs::Windows, "code.cmd", win_evil),
            Ok(os_vec(&["code.cmd", "."]))
        );
        assert_eq!(
            ide_argv_for(TargetOs::Windows, "cmd /c code {dir}", win_evil),
            Ok(os_vec(&["cmd", "/c", "code", "."]))
        );
        assert_eq!(
            ide_argv_for(
                TargetOs::Windows,
                "\"C:\\Program Files\\VS Code\\bin\\code.cmd\"",
                win_evil
            ),
            Ok(os_vec(&["C:\\Program Files\\VS Code\\bin\\code.cmd", "."]))
        );
        assert_eq!(
            ide_argv_for(TargetOs::Linux, "code.cmd", win_evil),
            Ok(vec![
                OsString::from("code.cmd"),
                win_evil.as_os_str().to_owned()
            ])
        );
    }

    fn launch(
        os: TargetOs,
        custom: Option<&str>,
        dir: &Path,
        have: impl Fn(&str) -> bool,
    ) -> Result<TerminalLaunch, String> {
        terminal_launch(os, custom, dir, have, || Ok(SYSTEM_DIR.into()))
    }

    const SYSTEM_DIR: &str = r"C:\Windows\System32";

    /// The launch of those that are an argv.
    fn terminal_argv(
        os: TargetOs,
        custom: Option<&str>,
        dir: &Path,
        have: impl Fn(&str) -> bool,
    ) -> Result<Vec<OsString>, String> {
        launch(os, custom, dir, have).map(|l| match l {
            TerminalLaunch::Argv(argv) => argv,
            other => panic!("not an argv: {other:?}"),
        })
    }

    fn a_cmd_window(dir: &str) -> Result<TerminalLaunch, String> {
        Ok(TerminalLaunch::NewConsole {
            program: Path::new(SYSTEM_DIR).join("cmd.exe"),
            dir: PathBuf::from(dir),
        })
    }

    /// Through `cmd /c start` the new cmd said it was out of memory
    /// (Windows 10 1809, HDIR-460).
    #[test]
    fn windows_without_wt_starts_cmd_itself_in_a_new_console() {
        for dir in [r"C:\work\a&calc;^%PATH%", r"C:\작업\my app's"] {
            let got = launch(TargetOs::Windows, None, Path::new(dir), |_| false);
            assert_eq!(got, a_cmd_window(dir), "{dir}");
        }
    }

    /// cmd takes `\\?\C:\x` for a network folder and goes to C:\Windows.
    #[test]
    fn a_new_console_is_given_the_plain_form_of_a_verbatim_disk_path() {
        for (dir, plain) in [
            (r"\\?\C:\x", r"C:\x"),
            (r"\\?\d:\", r"d:\"),
            (r"\\?\C:\작업\my app's & co", r"C:\작업\my app's & co"),
            (r"\\.\C:\x", r"C:\x"),
            // already plain, or no disk path
            (r"C:\x", r"C:\x"),
            (r"\\?\C:", r"\\?\C:"),
            ("//?/C:/x", "C:/x"),
            // the plain form would be read as another folder
            (r"\\?\C:\x\foo.", r"\\?\C:\x\foo."),
            (r"\\?\C:\x\foo ", r"\\?\C:\x\foo "),
            (r"\\.\C:\foo.\x", r"\\.\C:\foo.\x"),
        ] {
            let got = launch(TargetOs::Windows, None, Path::new(dir), |_| false);
            assert_eq!(got, a_cmd_window(plain), "{dir}");
        }
    }

    #[test]
    fn terminal_argv_per_os_and_custom() {
        let dir = Path::new("/work/my app");

        // Custom command appends dir or substitutes {dir}
        assert_eq!(
            terminal_argv(TargetOs::Mac, Some("kitty --single-instance"), dir, |_| {
                false
            }),
            Ok(vec![
                OsString::from("kitty"),
                OsString::from("--single-instance"),
                dir.as_os_str().to_owned()
            ])
        );
        assert_eq!(
            terminal_argv(
                TargetOs::Linux,
                Some("wezterm start --cwd {dir}"),
                dir,
                |_| false
            ),
            Ok(vec![
                OsString::from("wezterm"),
                OsString::from("start"),
                OsString::from("--cwd"),
                dir.as_os_str().to_owned()
            ])
        );

        // macOS default
        assert_eq!(
            terminal_argv(TargetOs::Mac, None, dir, |_| false),
            Ok(os_vec(&["open", "-a", "Terminal", "/work/my app"]))
        );

        // Windows: wt.exe preferred, cmd.exe fallback — neither receives dir as an arg
        // so `;`, `&`, `^`, `%` cannot inject commands; spawn_detached sets current_dir.
        let win_evil = Path::new(r"C:\work\a&calc;^%PATH%");
        assert_eq!(
            terminal_argv(TargetOs::Windows, None, win_evil, |p| p == "wt.exe"),
            Ok(os_vec(&["wt.exe", "-d", "."]))
        );
        // Inline {dir} substitution inside a token
        assert_eq!(
            terminal_argv(
                TargetOs::Linux,
                Some("gnome-terminal --working-directory={dir}"),
                dir,
                |_| false
            ),
            Ok(os_vec(&[
                "gnome-terminal",
                "--working-directory=/work/my app"
            ]))
        );
        assert_eq!(
            find_default_ide_for(TargetOs::Windows, |p| p == "code.cmd"),
            Some("code.cmd")
        );

        // Linux fallbacks
        assert_eq!(
            terminal_argv(TargetOs::Linux, None, dir, |p| p == "x-terminal-emulator"),
            Ok(os_vec(&["x-terminal-emulator"]))
        );
        assert_eq!(
            terminal_argv(TargetOs::Linux, None, dir, |p| p == "gnome-terminal"),
            Ok(os_vec(&[
                "gnome-terminal",
                "--working-directory=/work/my app"
            ]))
        );
        assert_eq!(
            terminal_argv(TargetOs::Linux, None, dir, |p| p == "konsole"),
            Ok(os_vec(&["konsole", "--workdir", "/work/my app"]))
        );
        assert_eq!(
            terminal_argv(TargetOs::Linux, None, dir, |p| p == "kitty"),
            Ok(os_vec(&["kitty", "--directory", "/work/my app"]))
        );
        assert_eq!(
            terminal_argv(TargetOs::Linux, None, dir, |p| p == "alacritty"),
            Ok(os_vec(&[
                "alacritty",
                "--working-directory",
                "/work/my app"
            ]))
        );
        assert_eq!(
            terminal_argv(TargetOs::Linux, None, dir, |p| p == "wezterm"),
            Ok(os_vec(&["wezterm", "start", "--cwd", "/work/my app"]))
        );
        assert_eq!(
            terminal_argv(TargetOs::Linux, None, dir, |p| p == "xterm"),
            Ok(os_vec(&["xterm"]))
        );
        assert!(terminal_argv(TargetOs::Linux, None, dir, |_| false).is_err());
    }

    /// `wt` reads a bare folder as the command to run, and a `;` as the end
    /// of one.
    #[test]
    fn windows_terminal_of_the_user_opens_in_the_folder() {
        let argv = |custom: &str| {
            let dir = Path::new(r"C:\a;b");
            terminal_argv(TargetOs::Windows, Some(custom), dir, |_| false)
        };
        let dir = r"C:\a\;b";
        for (custom, want) in [
            ("wt.exe", &["wt.exe", "-d", "."][..]),
            (r"C:\x\WT.EXE -w 0", &[r"C:\x\WT.EXE", "-w", "0", "-d", "."]),
            ("wt -M nt -p X", &["wt", "-M", "nt", "-p", "X", "-d", "."]),
            ("wt sp -s .5 -D", &["wt", "sp", "-s", ".5", "-D", "-d", "."]),
            ("wt --title=x", &["wt", "--title=x", "-d", "."]),
            ("wt -d=~", &["wt", "-d=~"]),
            ("wt -d {dir}", &["wt", "-d", dir]),
            ("wt -d ~ -p X", &["wt", "-d", "~", "-p", "X"]),
            // what is after a command is the command's
            ("wt pwsh -wd {dir}", &["wt", "pwsh", "-wd", dir]),
            ("wt wsl --cd", &["wt", "wsl", "--cd", dir]),
            (
                "wt -p X wsl -d U",
                &["wt", "-p", "X", "wsl", "-d", "U", dir],
            ),
            // not ours to touch
            ("alacritty --cwd", &["alacritty", "--cwd", r"C:\a;b"]),
            ("cmd /k pushd {dir}", &["cmd", "/k", "pushd", r"C:\a;b"]),
        ] {
            assert_eq!(argv(custom), Ok(os_vec(want)), "{custom}");
        }
        let elsewhere = terminal_argv(TargetOs::Linux, Some("wt"), Path::new("/x"), |_| false);
        assert_eq!(elsewhere, Ok(os_vec(&["wt", "/x"])));
    }

    /// cmd refuses to be in a network folder and goes to C:\Windows.
    #[test]
    fn a_network_folder_opens_in_powershell() {
        let of = |dir: &str| {
            let argv = terminal_argv(TargetOs::Windows, None, Path::new(dir), |_| false).unwrap();
            assert!(argv.iter().all(|a| !a.to_string_lossy().contains("share")));
            argv[0].to_string_lossy().into_owned()
        };
        for dir in [r"\\nas\share\x", r"\\?\UNC\nas\share\x", "//nas/share/x"] {
            assert_eq!(of(dir), "powershell.exe", "{dir}");
        }
        // cmd takes a volume by its name for a network folder too
        for dir in [r"\\?\Volume{12}\x", r"\\.\volume{12}\", "//?/Volume{12}/x"] {
            assert_eq!(of(dir), "powershell.exe", "{dir}");
        }
        for dir in [r"C:\x", r"\\?\C:\x"] {
            let got = launch(TargetOs::Windows, None, Path::new(dir), |_| false);
            assert_eq!(got, a_cmd_window(r"C:\x"), "{dir}");
        }
        let wt = terminal_argv(TargetOs::Windows, None, Path::new(r"\\nas\share"), |_| true);
        assert_eq!(wt, Ok(os_vec(&["wt.exe", "-d", "."])));
    }

    #[test]
    fn a_system_folder_that_is_not_told_fails_only_what_needs_it() {
        let launch = |dir: &str, wt: bool| {
            let told = || Err("no system folder".to_string());
            terminal_launch(TargetOs::Windows, None, Path::new(dir), |_| wt, told)
        };
        assert_eq!(launch(r"C:\x", false), Err("no system folder".to_string()));
        assert!(launch(r"C:\x", true).is_ok());
        assert!(launch(r"\\nas\share", false).is_ok());
    }

    #[test]
    fn a_console_line_quotes_the_program_and_each_argument() {
        let program = Path::new(r"C:\a b & 한글\it's.exe");
        assert_eq!(console_line(program, &[]), r#""C:\a b & 한글\it's.exe""#);
        let args = os_vec(&["--exact", "새 폴더 & x"]);
        assert_eq!(
            console_line(program, &args),
            r#""C:\a b & 한글\it's.exe" "--exact" "새 폴더 & x""#
        );
    }

    /// In the name of the folder of the copy of this test binary that
    /// [`a_console_starts_its_program_in_the_folder`] runs.
    #[cfg(windows)]
    const HELPER_MARK: &str = "hdir-460-helper";

    /// Run by [`a_console_starts_its_program_in_the_folder`], from a copy in a
    /// marked folder: says beside itself where it was started and with what.
    /// From anywhere else it writes nothing.
    #[cfg(windows)]
    #[test]
    #[ignore = "a helper of a_console_starts_its_program_in_the_folder"]
    fn say_where_a_console_started() {
        let exe = std::env::current_exe().unwrap();
        let home = exe.parent().unwrap();
        if !home.to_string_lossy().contains(HELPER_MARK) {
            return;
        }
        let mut said = vec![std::env::current_dir().unwrap().into_os_string()];
        said.extend(std::env::args_os());
        let said: Vec<_> = said.iter().map(|s| s.to_string_lossy()).collect();
        // (whole at once for the one who waits for it)
        std::fs::write(home.join("said.part"), said.join("\n")).unwrap();
        std::fs::rename(home.join("said.part"), home.join("said")).unwrap();
    }

    /// The window closes when the program ends; nothing in it waits for a key.
    #[cfg(windows)]
    #[test]
    fn a_console_starts_its_program_in_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().join(format!("{HELPER_MARK} 프로그램 a & b"));
        let folder = t.path().join("새 폴더 it's & more");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&folder).unwrap();
        let program = home.join("console-helper.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();
        let module = module_path!().split_once("::").unwrap().1;
        let helper = format!("{module}::say_where_a_console_started");
        let args = os_vec(&["--exact", &helper, "--ignored", "--nocapture"]);

        assert_eq!(create_console_with(&program, &args, &folder), Ok(()));

        let until = std::time::Instant::now() + Duration::from_secs(30);
        let said = loop {
            if let Ok(said) = std::fs::read_to_string(home.join("said")) {
                break said;
            }
            assert!(std::time::Instant::now() < until, "nothing was said");
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut said = said.lines();
        let cwd = said.next().unwrap();
        assert_eq!(
            std::fs::canonicalize(cwd).unwrap(),
            std::fs::canonicalize(&folder).unwrap()
        );
        let mut line = vec![program.to_string_lossy().into_owned()];
        line.extend(args.iter().map(|a| a.to_string_lossy().into_owned()));
        assert_eq!(said.collect::<Vec<_>>(), line);

        let gone = folder.join("no such.exe");
        assert!(SystemLauncher.open_console(&gone, &folder).is_err());
        // the program cannot be removed while it runs
        while std::fs::remove_dir_all(t.path()).is_err() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_shells_named_for_windows_are_there() {
        let run = |argv: &[&str]| {
            let out = Command::new(argv[0]).args(&argv[1..]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let system = system_dir().unwrap();
        assert!(system.join("cmd.exe").is_file(), "{}", system.display());
        let shell = r"$PSHOME+'\powershell.exe'";
        assert!(IN_POWERSHELL.contains(shell));
        let named = run(&["powershell.exe", "-NoProfile", "-Command", shell]);
        assert!(Path::new(&named).is_file(), "{named}");
    }

    #[test]
    fn url_opener_argv_for_each_os_and_rejects_bad_urls() {
        let url = "https://github.com/hunchulchoi/hdir#readme";
        assert_eq!(
            url_opener_argv_for(TargetOs::Mac, url),
            Ok(os_vec(&["open", url]))
        );
        assert_eq!(
            url_opener_argv_for(TargetOs::Linux, url),
            Ok(os_vec(&["xdg-open", url]))
        );
        assert_eq!(
            url_opener_argv_for(TargetOs::Windows, url),
            Ok(os_vec(&[
                "rundll32.exe",
                "url.dll,FileProtocolHandler",
                url
            ]))
        );
        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "https://example.com/a b",
            "https://example.com/\nfoo",
        ] {
            assert!(url_opener_argv_for(TargetOs::Mac, bad).is_err(), "{bad:?}");
        }
    }
}
