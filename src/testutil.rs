//! Test helpers shared by modules that run remote commands through a
//! [`RemoteSession`] with a fake [`Cmd`].

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::remote::{RemoteOs, ScpMode, SshTarget};
use crate::session::{Cmd, CmdOutput, RemoteSession};
use crate::sftp::{Sftp, SftpError};

type SftpOpener = Box<dyn Fn() -> Result<Sftp, SftpError> + Send + Sync>;
type Responder = Box<dyn Fn(&[String]) -> CmdOutput + Send + Sync>;

/// Records every argv and answers through a closure.
pub struct FakeCmd {
    pub log: Mutex<Vec<Vec<String>>>,
    /// The argvs that came through `run_transfer` (also in `log`).
    pub transfers: Mutex<Vec<Vec<String>>>,
    /// The argvs that came through `run_cancellable` (also in the others).
    pub cancellable: Mutex<Vec<Vec<String>>>,
    /// What came on stdin through `run_with_stdin` (the argv is in `log`).
    pub stdins: Mutex<Vec<Vec<u8>>>,
    respond: Responder,
    /// Gives the SFTP connections; without it none can be had.
    sftp: Mutex<Option<SftpOpener>>,
    /// The argvs of `open_sftp`.
    pub sftp_opens: Mutex<Vec<Vec<String>>>,
    /// [`FakeCmd::streams_of`]
    streams: Mutex<Option<(&'static str, Arc<FakeStreamCmd>)>>,
}

impl FakeCmd {
    pub fn new(respond: impl Fn(&[String]) -> CmdOutput + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            log: Mutex::new(Vec::new()),
            transfers: Mutex::new(Vec::new()),
            cancellable: Mutex::new(Vec::new()),
            stdins: Mutex::new(Vec::new()),
            respond: Box::new(respond),
            sftp: Mutex::new(None),
            sftp_opens: Mutex::new(Vec::new()),
            streams: Mutex::new(None),
        })
    }

    /// Answer `open_sftp` with connections from `open`.
    pub fn serve_sftp(&self, open: impl Fn() -> Result<Sftp, SftpError> + Send + Sync + 'static) {
        *self.sftp.lock().unwrap() = Some(Box::new(open));
    }

    /// The remote shell commands run through `ssh ... -- host CMD`, in order.
    pub fn remote_cmds(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter_map(|a| remote_cmd(a).map(str::to_string))
            .collect()
    }

    /// The remote shell commands run without the short timeout.
    pub fn long_cmds(&self) -> Vec<String> {
        self.transfers
            .lock()
            .unwrap()
            .iter()
            .filter_map(|a| remote_cmd(a).map(str::to_string))
            .collect()
    }

    /// Every argv whose program is `scp`.
    pub fn scp_calls(&self) -> Vec<Vec<String>> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a.first().is_some_and(|p| p == "scp"))
            .cloned()
            .collect()
    }
}

/// `a` without the `-E <log>` that a master start puts after `ssh`.
pub fn without_log(a: &[String]) -> Vec<String> {
    let mut a = a.to_vec();
    if a.get(1).is_some_and(|x| x == "-E") {
        a.drain(1..3);
    }
    a
}

/// `CMD` of an `ssh ... -- host CMD` argv built by `exec_argv`.
pub fn remote_cmd(a: &[String]) -> Option<&str> {
    if a.first().map(String::as_str) != Some("ssh") {
        return None;
    }
    let i = a.iter().position(|s| s == "--")?;
    a.get(i + 2).map(String::as_str)
}

/// `s` with the [`crate::remote::login_safe`] command in it (as a joined
/// argv in a test's log holds it) shown as the script it carries.
pub fn unwrap_login(s: &str) -> String {
    let head = "sh -c 'eval \"$(printf \"";
    let tail = "\")\"'";
    let Some(i) = s.find(head) else {
        return s.to_string();
    };
    let Some(j) = s[i..].find(tail).map(|j| i + j + tail.len()) else {
        return s.to_string();
    };
    match crate::remote::login_unwrap(&s.as_bytes()[i..j]) {
        Some(script) => format!("{}{}{}", &s[..i], String::from_utf8_lossy(&script), &s[j..]),
        None => s.to_string(),
    }
}

/// The argv as text; the remote command of an `ssh` one as it was before
/// [`crate::remote::login_safe`] wrapped it (what the tests asked for).
pub fn strs(argv: &[OsString]) -> Vec<String> {
    argv.iter()
        .map(|a| {
            // the wrapper is ASCII (its `\` must stay one, on Windows too)
            let b = a.to_string_lossy();
            match crate::remote::login_unwrap(b.as_bytes()) {
                Some(s) => crate::platform::os_from_bytes(s)
                    .to_string_lossy()
                    .into_owned(),
                None => a.to_string_lossy().into_owned(),
            }
        })
        .collect()
}

impl FakeCmd {
    /// A stream whose command contains `part` is one of `streams`: it ends
    /// when the test says so.
    pub fn streams_of(&self, part: &'static str, streams: Arc<FakeStreamCmd>) {
        *self.streams.lock().unwrap() = Some((part, streams));
    }
}

impl Cmd for FakeCmd {
    fn open_sftp(&self, argv: &[OsString], _limit: Duration) -> Result<Sftp, SftpError> {
        self.sftp_opens.lock().unwrap().push(strs(argv));
        match &*self.sftp.lock().unwrap() {
            Some(open) => open(),
            None => Err(SftpError::Disconnected("no sftp".into())),
        }
    }
    fn run(&self, argv: &[OsString]) -> CmdOutput {
        let a = strs(argv);
        self.log.lock().unwrap().push(a.clone());
        let out = (self.respond)(&a);
        // a test that answers the folder check with a bare success means
        // "no folders": answer it as a server would (one flag per name)
        if out.code == Some(0)
            && out.stdout.is_empty()
            && let Some(o) = remote_cmd(&a).and_then(fake_dirs)
        {
            return o;
        }
        out
    }
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        self.run(argv)
    }
    fn run_with_stdin(
        &self,
        argv: &[OsString],
        stdin: &[u8],
        _limit: std::time::Duration,
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<CmdOutput, String> {
        self.stdins.lock().unwrap().push(stdin.to_vec());
        Ok(self.run(argv))
    }
    fn run_transfer(&self, argv: &[OsString]) -> CmdOutput {
        self.transfers.lock().unwrap().push(strs(argv));
        self.run(argv)
    }
    fn run_cancellable(
        &self,
        argv: &[OsString],
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> CmdOutput {
        self.cancellable.lock().unwrap().push(strs(argv));
        self.run_transfer(argv)
    }
    /// A stream is answered as a run that has already ended: what `run`
    /// answers, then its exit code (an action that ends by itself).
    fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
        let streams = self.streams.lock().unwrap().clone();
        if let Some((part, streams)) = streams
            && remote_cmd(&strs(argv)).is_some_and(|c| c.contains(part))
        {
            self.log.lock().unwrap().push(strs(argv));
            return streams.spawn_stream(argv);
        }
        Ok(ended_stream(self.run(argv)))
    }
    /// A pipe is answered as one argv: `["pipe", <from...>, "|", <to...>]`;
    /// the reply is the `to` side's (the `from` side succeeds), unless its
    /// stderr starts with `from:`: then it is the sending side's.
    fn run_pipe(
        &self,
        from: &[OsString],
        to: &[OsString],
        _cancel: &std::sync::atomic::AtomicBool,
    ) -> (CmdOutput, CmdOutput) {
        let mut all = vec![OsString::from("pipe")];
        all.extend(from.iter().cloned());
        all.push(OsString::from("|"));
        all.extend(to.iter().cloned());
        let out = self.run_transfer(&all);
        // a reply whose stderr starts with "from:" is the sending side's
        if out.stderr.starts_with(b"from:") {
            return (out, fail(141, "broken pipe\n"));
        }
        (ok(""), out)
    }
}

/// The handle of a [`FakeCmd`] stream: it has ended with this code.
struct Ended(Option<i32>);

/// A run that has already ended, as a stream.
pub fn ended_stream(out: CmdOutput) -> Stream {
    Stream {
        stdout: Box::new(std::io::Cursor::new(out.stdout)),
        stderr: Box::new(std::io::Cursor::new(out.stderr)),
        handle: Arc::new(Ended(out.code)),
    }
}

impl StreamHandle for Ended {
    fn kill(&self) {}
    fn wait(&self) -> Option<i32> {
        self.0
    }
    fn wait_for(&self, _limit: std::time::Duration) -> Option<Option<i32>> {
        Some(self.0)
    }
}

impl FakeCmd {
    /// Every pipe run, as the combined argv `run_pipe` answers.
    pub fn pipe_calls(&self) -> Vec<Vec<String>> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a.first().is_some_and(|p| p == "pipe"))
            .cloned()
            .collect()
    }
}

/// The two halves of a `pipe` argv from [`FakeCmd`]: what was read and
/// where it was unpacked, as `host:dir/name` / `host:stage` or local paths.
pub fn pipe_ends(a: &[String]) -> (String, String) {
    let bar = a.iter().position(|x| x == "|").expect("a pipe argv");
    let (from, to) = (&a[1..bar], &a[bar + 1..]);
    let quoted = |s: &str, after: &str| -> String {
        s.split_once(after)
            .map(|(_, r)| {
                // shell quoting as built by sh_quote: '...' with '\'' inside
                let mut out = String::new();
                let mut rest = r;
                while let Some(body) = rest.strip_prefix('\'') {
                    let end = body.find('\'').unwrap();
                    out.push_str(&body[..end]);
                    rest = &body[end + 1..];
                    match rest.strip_prefix("\\'") {
                        Some(r2) => {
                            out.push('\'');
                            rest = r2;
                        }
                        None => break,
                    }
                }
                out
            })
            .unwrap_or_default()
    };
    let side = |part: &[String], reading: bool| -> String {
        if part.first().is_some_and(|p| p == "ssh") {
            let host = &part[part.iter().position(|x| x == "--").unwrap() + 1];
            let cmd = remote_cmd(part).unwrap_or_default();
            let dir = quoted(cmd, "cd -- ");
            if reading {
                let name = quoted(cmd, " -cf - ./"); // `tar` or `tar --acls`
                format!("{host}:{dir}/{name}")
            } else {
                format!("{host}:{dir}")
            }
        } else if part.first().is_some_and(|p| p == "sh") && reading {
            // local_tar_out: sh -c SCRIPT sh DIR ID NAME
            format!("{}/{}", part[4], part[6])
        } else {
            let c = part.iter().position(|x| x == "-C").unwrap();
            if reading {
                let name = part[c + 2].strip_prefix("./").unwrap_or(&part[c + 2]);
                format!("{}/{name}", part[c + 1])
            } else {
                part[c + 1].clone()
            }
        }
    };
    (side(from, true), side(to, false))
}

pub fn ok(stdout: &str) -> CmdOutput {
    CmdOutput {
        code: Some(0),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

pub fn code(c: i32) -> CmdOutput {
    CmdOutput {
        code: Some(c),
        ..CmdOutput::default()
    }
}

pub fn fail(c: i32, stderr: &str) -> CmdOutput {
    CmdOutput {
        code: Some(c),
        stdout: Vec::new(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

/// Everyone may do everything in the folder `d` of a test, and in what is
/// made there.
#[cfg(windows)]
pub fn open_to_everyone(d: &std::path::Path) {
    let o = std::process::Command::new("icacls")
        .arg(d)
        .args(["/grant", "*S-1-1-0:(OI)(CI)(F)"])
        .output()
        .unwrap();
    assert!(o.status.success(), "{o:?}");
}

pub fn session(cmd: Arc<FakeCmd>) -> Arc<RemoteSession> {
    session_mode(cmd, ScpMode::Sftp)
}

pub fn session_mode(cmd: Arc<FakeCmd>, mode: ScpMode) -> Arc<RemoteSession> {
    Arc::new(RemoteSession::new(
        "prod".into(),
        SshTarget {
            host: "prod-web".into(),
            port: None,
            control_path: PathBuf::from("/tmp/hdir-1/cm-%C"),
        },
        RemoteOs::Linux,
        mode,
        cmd,
    ))
}

/// A program that has been forked and does not come to its `exec` until this
/// is dropped: until then it has a copy of every file that was open. Hold it
/// for a few lines only, since the files of the other tests are among them.
#[cfg(unix)]
pub struct HeldStart {
    go: std::io::PipeWriter,
    starter: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl HeldStart {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        use std::io::Read as _;
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;
        let (mut forked, tell) = std::io::pipe().unwrap();
        let (wait, go) = std::io::pipe().unwrap();
        let go_fd = go.as_raw_fd();
        // (`spawn` returns after the `exec` only)
        let starter = std::thread::spawn(move || {
            let mut cmd = std::process::Command::new("true");
            // SAFETY: only `alarm`, `close`, `write` and `read` are called
            // between fork and exec, on descriptors that are open there, and
            // `errno` is read; nothing allocates or takes a lock.
            unsafe {
                cmd.pre_exec(move || {
                    let mut byte = [0u8];
                    // when the test process dies, `read` ends: its own copy
                    // is closed. (another held start may have one: then the
                    // alarm ends this)
                    libc::alarm(600);
                    libc::close(go_fd);
                    libc::write(tell.as_raw_fd(), byte.as_ptr().cast(), 1);
                    while libc::read(wait.as_raw_fd(), byte.as_mut_ptr().cast(), 1) < 0
                        && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
                    {
                    }
                    Ok(())
                });
            }
            let _ = cmd.status();
        });
        // (made first: a failure below lets the program go as well)
        let held = Self {
            go,
            starter: Some(starter),
        };
        forked.read_exact(&mut [0]).expect("nothing was started");
        held
    }
}

#[cfg(unix)]
impl Drop for HeldStart {
    fn drop(&mut self) {
        use std::io::Write as _;
        // a byte, not the close alone: another held start may have a copy
        let _ = self.go.write_all(&[1]);
        if let Some(starter) = self.starter.take() {
            let _ = starter.join();
        }
    }
}

/// Write a script that a test then runs. A child process writes it, because
/// a file this process has open for writing can't be run on Linux ("text
/// file busy"), and closing it first isn't enough: a program another test
/// starts at that moment gets a copy of the open file and keeps it until its
/// own `exec`. Renaming the file afterwards doesn't help either.
#[cfg(unix)]
pub fn write_script(path: &std::path::Path, text: &str) {
    use std::io::Write as _;
    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let written = stdin.write_all(text.as_bytes());
    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "writing {}: {status}", path.display());
    written.unwrap();
}

/// Makes a file this process wrote a script that a test can run: the same
/// text in a new file, written the way of [`write_script`].
#[cfg(unix)]
pub fn make_script(path: &std::path::Path) {
    let text = std::fs::read_to_string(path).unwrap();
    std::fs::remove_file(path).unwrap();
    write_script(path, &text);
}

/// Runs `ssh ... -- host CMD` as `sh -c CMD` on this machine (with `HOME`
/// set) and `scp` as a file copy (uploads and downloads; source names must
/// not need SFTP glob escaping), so remote scripts can be exercised for real.
/// The session's `os` must match this machine (`stat` flags).
#[cfg(unix)]
pub struct LocalSh {
    pub home: PathBuf,
}

#[cfg(unix)]
impl Cmd for LocalSh {
    fn run(&self, argv: &[OsString]) -> CmdOutput {
        let a = strs(argv);
        let done = |o: std::process::Output| CmdOutput {
            code: o.status.code(),
            stdout: o.stdout,
            stderr: o.stderr,
        };
        if a[0] == "scp" {
            let (src, dst) = (&a[a.len() - 2], &a[a.len() - 1]);
            let src = src.strip_prefix("prod-web:").unwrap_or(src);
            let dst = dst.strip_prefix("prod-web:").unwrap_or(dst);
            // A download into a directory keeps the source's name.
            let dst = match std::path::Path::new(dst) {
                d if d.is_dir() => d.join(std::path::Path::new(src).file_name().unwrap()),
                d => d.to_path_buf(),
            };
            // Truncate in place like scp does (keeps the target's mode).
            return match std::fs::read(src).and_then(|b| std::fs::write(dst, b)) {
                Ok(()) => ok(""),
                Err(e) => fail(1, &format!("scp: {e}\n")),
            };
        }
        if a.get(1).is_some_and(|a| a == "-G") {
            return ok("user deploy\nhostname prod-web\nport 22\n");
        }
        // a command of this side (a look at what arrived)
        if a[0] == "sh" {
            return done(
                std::process::Command::new("sh")
                    .args(&argv[1..])
                    .current_dir(self.stands_in())
                    .output()
                    .unwrap(),
            );
        }
        match remote_cmd(&a) {
            Some(c) => done(
                std::process::Command::new("sh")
                    .arg("-c")
                    .arg(c)
                    .env("HOME", &self.home)
                    .env("PATH", self.path())
                    .current_dir(self.stands_in())
                    .output()
                    .unwrap(),
            ),
            None => fail(1, "unsupported\n"),
        }
    }
    fn run_interactive(&self, argv: &[OsString]) -> CmdOutput {
        self.run(argv)
    }
    fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
        use std::process::Stdio;
        let argv = self.here(argv);
        let mut child = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        Ok(Stream {
            stdout: Box::new(child.stdout.take().unwrap()),
            stderr: Box::new(child.stderr.take().unwrap()),
            handle: Arc::new(OverSsh {
                stdin: Mutex::new(child.stdin.take()),
                child: Mutex::new(child),
            }),
        })
    }
    /// An `ssh ... -- host CMD` end runs here as well, a local one as it is.
    fn run_pipe(
        &self,
        from: &[OsString],
        to: &[OsString],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> (CmdOutput, CmdOutput) {
        let limit = std::time::Duration::from_secs(30);
        crate::session::run_pipe_cancellable(&self.here(from), &self.here(to), limit, cancel)
    }
    fn run_with_stdin(
        &self,
        argv: &[OsString],
        stdin: &[u8],
        limit: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<CmdOutput, String> {
        crate::session::SystemCmd.run_with_stdin(&self.here(argv), stdin, limit, cancel)
    }
}

/// A program of [`LocalSh`]: the end of the `ssh` here sends it no signal, it
/// only finds its stdin closed.
#[cfg(unix)]
struct OverSsh {
    child: Mutex<std::process::Child>,
    stdin: Mutex<Option<std::process::ChildStdin>>,
}

#[cfg(unix)]
impl StreamHandle for OverSsh {
    fn feed(&self, bytes: &[u8]) -> Result<(), String> {
        use std::io::Write;
        let mut stdin = self.stdin.lock().unwrap();
        let wrote = stdin.as_mut().ok_or("closed")?.write_all(bytes);
        wrote.map_err(|e| e.to_string())
    }
    fn kill(&self) {
        self.stdin.lock().unwrap().take();
    }
    fn wait(&self) -> Option<i32> {
        self.child.lock().unwrap().wait().ok()?.code()
    }
    fn wait_for(&self, limit: Duration) -> Option<Option<i32>> {
        let start = std::time::Instant::now();
        loop {
            if let Ok(Some(s)) = self.child.lock().unwrap().try_wait() {
                return Some(s.code());
            }
            if start.elapsed() >= limit {
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(unix)]
impl LocalSh {
    /// Where a command starts: never in the repository that the tests run in.
    fn stands_in(&self) -> PathBuf {
        match self.home.is_dir() {
            true => self.home.clone(),
            false => std::env::temp_dir(),
        }
    }

    /// The programs that a test gave the server (see [`server_program`])
    /// before those of this machine.
    fn path(&self) -> OsString {
        let mut path = self.home.join(PROGRAMS).into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap_or_default());
        path
    }

    /// The command of an `ssh` for this machine, in its home like
    /// [`run`](Cmd::run) has it; any other `argv` as it is.
    fn here(&self, argv: &[OsString]) -> Vec<OsString> {
        let a = strs(argv);
        let Some(cmd) = remote_cmd(&a) else {
            return argv.to_vec();
        };
        const IN_HOME: &str = "HOME=$1; export HOME; cd \"$2\" || exit 1; exec sh -c \"$3\"";
        let mut v = ["sh", "-c", IN_HOME, "sh"].map(OsString::from).to_vec();
        v.push(self.home.as_os_str().to_os_string());
        v.push(self.stands_in().into());
        v.push(cmd.into());
        v
    }
}

/// The `RemoteOs` matching `stat` on this machine.
#[cfg(unix)]
pub fn local_os() -> RemoteOs {
    if cfg!(target_os = "linux") {
        RemoteOs::Linux
    } else {
        RemoteOs::Bsd
    }
}

#[cfg(unix)]
pub fn local_session(home: &std::path::Path) -> Arc<RemoteSession> {
    local_session_at(home, "prod-web")
}

/// The same with another name for the server.
#[cfg(unix)]
pub fn local_session_at(home: &std::path::Path, host: &str) -> Arc<RemoteSession> {
    Arc::new(RemoteSession::new(
        "prod".into(),
        SshTarget {
            host: host.into(),
            port: None,
            control_path: PathBuf::from("/tmp/hdir-1/cm-%C"),
        },
        local_os(),
        ScpMode::Sftp,
        Arc::new(LocalSh {
            home: home.to_path_buf(),
        }),
    ))
}

/// Answer a `transfer::stage_cmd` (`cd -- '<dir>' ... mktemp -d "$t"`)
/// with `<dir>` as the physical dir and `<dir>/.hdir-xfer.ABC123`.
pub fn fake_mktemp(cmd: &str) -> Option<CmdOutput> {
    if !cmd.contains("mktemp -d \"$t\"") {
        return None;
    }
    let dir = cmd.strip_prefix("cd -- '")?.split_once('\'')?.0;
    let sep = if dir == "/" { "" } else { "/" };
    Some(ok(&format!("{dir}\0{dir}{sep}.hdir-xfer.ABC123\0")))
}

/// Answer a `transfer::dirs_cmd` ("is it a folder?" for each name) with
/// "no" for every name, as a server would for names it does not have.
pub fn fake_dirs(cmd: &str) -> Option<CmdOutput> {
    if !cmd.contains("then printf 1; else printf 0") {
        return None;
    }
    let list = cmd.split_once("; for f in ")?.1.split_once("; do ")?.0;
    // the words of a sh_quote'd list: spaces outside quotes part them
    let (mut n, mut quoted, mut word) = (0, false, false);
    let mut chars = list.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                quoted = !quoted;
                word = true;
            }
            '\\' if !quoted => {
                chars.next();
                word = true;
            }
            ' ' if !quoted => {
                n += usize::from(word);
                word = false;
            }
            _ => word = true,
        }
    }
    n += usize::from(word);
    Some(ok(&"0".repeat(n)))
}

/// Answer a `transfer::quarantine_cmd` with a fixed `.hdir-del.Q1`.
pub fn fake_quarantine(cmd: &str) -> Option<CmdOutput> {
    cmd.contains("mktemp -d .hdir-del.")
        .then(|| ok(".hdir-del.Q1\0"))
}

/// The items [`AliasDir::nested`] makes, with distinct contents.
pub const NESTED: [(&str, &str); 4] = [
    ("foo/x", "X-foo"),
    ("foo./x", "X-foo-dot!"),
    ("a.txt", "A"),
    ("a.txt.", "A-dot"),
];

/// A temp folder holding names Win32 reads as other items (`foo` next to
/// `foo.` and `foo `, `a.txt` next to `a.txt.`), made through `\\?\` paths
/// so each is its own item. Elsewhere the same names are ordinary.
pub struct AliasDir {
    dir: tempfile::TempDir,
}

#[cfg(windows)]
fn spell(p: PathBuf) -> PathBuf {
    crate::platform::verbatim_form(&p).unwrap()
}

#[cfg(not(windows))]
fn spell(p: PathBuf) -> PathBuf {
    p
}

impl Default for AliasDir {
    fn default() -> Self {
        Self::new()
    }
}

impl AliasDir {
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    /// The plain path of the root (what a user would have as `cwd`).
    pub fn root(&self) -> &std::path::Path {
        self.dir.path()
    }

    /// The path of `rel` (parts split on `/`) that always names that item.
    pub fn at(&self, rel: &str) -> PathBuf {
        let p = rel
            .split('/')
            .filter(|s| !s.is_empty())
            .fold(self.dir.path().to_path_buf(), |p, n| p.join(n));
        spell(p)
    }

    pub fn dir(&self, rel: &str) {
        std::fs::create_dir(self.at(rel)).unwrap();
    }

    pub fn file(&self, rel: &str, text: &str) {
        std::fs::write(self.at(rel), text).unwrap();
    }

    pub fn read(&self, rel: &str) -> Option<String> {
        std::fs::read_to_string(self.at(rel)).ok()
    }

    pub fn exists(&self, rel: &str) -> bool {
        std::fs::symlink_metadata(self.at(rel)).is_ok()
    }

    /// Under `at` (made if missing): `foo/x`, `foo./x`, `a.txt`, `a.txt.`,
    /// each with its own content ([`NESTED`]).
    pub fn nested(&self, at: &str) {
        if !self.exists(at) {
            self.dir(at);
        }
        for (rel, text) in NESTED {
            if rel.ends_with("/x") {
                let dir = format!("{at}/{}", rel.trim_end_matches("/x"));
                if !self.exists(&dir) {
                    self.dir(&dir);
                }
            }
            self.file(&format!("{at}/{rel}"), text);
        }
    }

    /// Every item of [`NESTED`] under `at` holds its own content.
    pub fn assert_nested(&self, at: &str) {
        for (rel, text) in NESTED {
            assert_eq!(
                self.read(&format!("{at}/{rel}")).as_deref(),
                Some(text),
                "{at}/{rel}"
            );
        }
    }

    /// `foo`, `foo.`, `foo ` each holding `in_<name>`, and `a.txt`,
    /// `a.txt.`, `a.txt ` holding `A`, `A-dot`, `A-space`.
    pub fn look_alikes() -> Self {
        let d = Self::new();
        for (dir, inner) in [("foo", "in_foo"), ("foo.", "in_dot"), ("foo ", "in_space")] {
            d.dir(dir);
            d.file(&format!("{dir}/{inner}"), inner);
        }
        d.file("a.txt", "A");
        d.file("a.txt.", "A-dot");
        d.file("a.txt ", "A-space");
        d
    }
}

impl Drop for AliasDir {
    fn drop(&mut self) {
        // the plain path of `foo.` would remove `foo`: clear through `\\?\`
        let _ = std::fs::remove_dir_all(self.at(""));
    }
}

// ---- long-lived children (log follow)

use std::collections::VecDeque;
use std::io::Read;
use std::sync::Condvar;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::session::{Stream, StreamHandle};

struct ChildState {
    /// `Some(code)` once it has ended (by itself or killed).
    ended: Mutex<Option<Option<i32>>>,
    cv: Condvar,
    /// Something else keeps stderr open after the end.
    err_held: std::sync::atomic::AtomicBool,
    killed: Mutex<bool>,
    killed_cv: Condvar,
    /// Messages of stdout the reader has taken so far.
    out_taken: std::sync::atomic::AtomicUsize,
    /// Somebody waited for its end (on unix it would stay else).
    waited: std::sync::atomic::AtomicBool,
    /// Its end was seen by a look that has a limit.
    reaped: std::sync::atomic::AtomicBool,
}

/// Reads what a test sends; an empty message is the end of the stream.
struct ChanReader {
    taken: Option<Arc<ChildState>>,
    rx: Receiver<Vec<u8>>,
    rest: Vec<u8>,
    eof: bool,
}

impl Read for ChanReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.rest.is_empty() && !self.eof {
            match self.rx.recv() {
                Ok(m) if !m.is_empty() => {
                    if let Some(st) = &self.taken {
                        st.out_taken
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    self.rest = m;
                }
                _ => self.eof = true,
            }
        }
        let n = self.rest.len().min(buf.len());
        buf[..n].copy_from_slice(&self.rest[..n]);
        self.rest.drain(..n);
        Ok(n)
    }
}

struct FakeHandle {
    st: Arc<ChildState>,
    out: Sender<Vec<u8>>,
    err: Sender<Vec<u8>>,
}

impl StreamHandle for FakeHandle {
    fn kill(&self) {
        *self.st.killed.lock().unwrap() = true;
        self.st.killed_cv.notify_all();
        finish(&self.st, &self.out, &self.err, Some(137));
    }
    fn wait(&self) -> Option<i32> {
        self.st
            .waited
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut ended = self.st.ended.lock().unwrap();
        while ended.is_none() {
            ended = self.st.cv.wait(ended).unwrap();
        }
        (*ended).flatten()
    }
    /// The limit is over at once: a test says whether it has ended.
    fn wait_for(&self, _limit: std::time::Duration) -> Option<Option<i32>> {
        let ended = *self.st.ended.lock().unwrap();
        if ended.is_some() {
            (self.st.reaped).store(true, std::sync::atomic::Ordering::SeqCst);
        }
        ended
    }
}

fn finish(st: &ChildState, out: &Sender<Vec<u8>>, err: &Sender<Vec<u8>>, code: Option<i32>) {
    {
        let mut ended = st.ended.lock().unwrap();
        if ended.is_none() {
            *ended = Some(code);
        }
    }
    st.cv.notify_all();
    let _ = out.send(Vec::new());
    if !st.err_held.load(std::sync::atomic::Ordering::SeqCst) {
        let _ = err.send(Vec::new());
    }
}

/// The test's end of a fake long-lived child.
pub struct FakeChild {
    st: Arc<ChildState>,
    out: Sender<Vec<u8>>,
    err: Sender<Vec<u8>>,
}

impl FakeChild {
    pub fn stdout(&self, bytes: &[u8]) {
        let _ = self.out.send(bytes.to_vec());
    }
    pub fn stderr(&self, bytes: &[u8]) {
        let _ = self.err.send(bytes.to_vec());
    }
    /// The child ends by itself with `code`.
    pub fn end(&self, code: Option<i32>) {
        finish(&self.st, &self.out, &self.err, code);
    }
    /// Its stdout ends, but the child itself stays.
    pub fn close_stdout(&self) {
        let _ = self.out.send(Vec::new());
    }
    /// Its stderr stays open after its end (held by another process).
    pub fn hold_stderr(&self) {
        self.st
            .err_held
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
    /// Blocks until the child was killed (a generous limit).
    pub fn wait_killed(&self) {
        let k = self.st.killed.lock().unwrap();
        let limit = std::time::Duration::from_secs(60);
        let (k, _) = self
            .st
            .killed_cv
            .wait_timeout_while(k, limit, |k| !*k)
            .unwrap();
        assert!(*k, "the child was not killed");
    }
    /// How many `stdout` messages the reader has taken so far.
    pub fn stdout_taken(&self) -> usize {
        self.st.out_taken.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// Whether its end was waited for, given some time.
    pub fn waited(&self) -> bool {
        let start = std::time::Instant::now();
        loop {
            if self.st.waited.load(std::sync::atomic::Ordering::SeqCst) {
                return true;
            }
            if start.elapsed() > std::time::Duration::from_secs(60) {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    /// Whether somebody has seen that it ended ([`StreamHandle::wait_for`]):
    /// a real one is a zombie until then.
    pub fn reaped(&self) -> bool {
        self.st.reaped.load(std::sync::atomic::Ordering::SeqCst)
    }
    pub fn killed(&self) -> bool {
        *self.st.killed.lock().unwrap()
    }
}

/// A [`Cmd`] whose `spawn_stream` hands out the fake children queued with
/// [`FakeStreamCmd::child`], in order.
pub struct FakeStreamCmd {
    queue: Mutex<VecDeque<Stream>>,
    pub argvs: Mutex<Vec<Vec<String>>>,
    /// Held by a test to make `spawn_stream` wait before it answers.
    pub gate: Mutex<()>,
    entered: Mutex<Option<Sender<()>>>,
    /// What `run` answers on stdout (a listing, for the tests of a pane).
    pub run_out: Mutex<Vec<u8>>,
}

impl FakeStreamCmd {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(VecDeque::new()),
            argvs: Mutex::new(Vec::new()),
            gate: Mutex::new(()),
            entered: Mutex::new(None),
            run_out: Mutex::new(Vec::new()),
        })
    }

    /// The next `spawn_stream` starts this child.
    pub fn child(&self) -> FakeChild {
        let (out_tx, out_rx) = mpsc::channel();
        let (err_tx, err_rx) = mpsc::channel();
        let st = Arc::new(ChildState {
            ended: Mutex::new(None),
            cv: Condvar::new(),
            err_held: std::sync::atomic::AtomicBool::new(false),
            killed: Mutex::new(false),
            killed_cv: Condvar::new(),
            out_taken: std::sync::atomic::AtomicUsize::new(0),
            waited: std::sync::atomic::AtomicBool::new(false),
            reaped: std::sync::atomic::AtomicBool::new(false),
        });
        self.queue.lock().unwrap().push_back(Stream {
            stdout: Box::new(ChanReader {
                taken: Some(Arc::clone(&st)),
                rx: out_rx,
                rest: Vec::new(),
                eof: false,
            }),
            stderr: Box::new(ChanReader {
                taken: None,
                rx: err_rx,
                rest: Vec::new(),
                eof: false,
            }),
            handle: Arc::new(FakeHandle {
                st: Arc::clone(&st),
                out: out_tx.clone(),
                err: err_tx.clone(),
            }),
        });
        FakeChild {
            st,
            out: out_tx,
            err: err_tx,
        }
    }

    /// Tells (once) when `spawn_stream` is entered, before the gate.
    pub fn entered(&self) -> Receiver<()> {
        let (tx, rx) = mpsc::channel();
        *self.entered.lock().unwrap() = Some(tx);
        rx
    }

    /// The remote commands of the `spawn_stream` calls.
    pub fn remote_cmds(&self) -> Vec<String> {
        self.argvs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|a| remote_cmd(a).map(str::to_string))
            .collect()
    }

    /// A session on this runner.
    pub fn session(self: &Arc<Self>) -> Arc<RemoteSession> {
        self.session_at("choi@example.com")
    }

    /// A session on this runner with another server.
    pub fn session_at(self: &Arc<Self>, host: &str) -> Arc<RemoteSession> {
        Arc::new(RemoteSession::new(
            "prod".into(),
            SshTarget {
                host: host.into(),
                port: None,
                control_path: PathBuf::from("/tmp/hdir-1/cm-%C"),
            },
            RemoteOs::Linux,
            ScpMode::Sftp,
            Arc::clone(self) as Arc<dyn Cmd>,
        ))
    }
}

impl Cmd for FakeStreamCmd {
    fn run(&self, _argv: &[OsString]) -> CmdOutput {
        CmdOutput {
            code: Some(0),
            stdout: self.run_out.lock().unwrap().clone(),
            stderr: Vec::new(),
        }
    }
    fn run_interactive(&self, _argv: &[OsString]) -> CmdOutput {
        ok("")
    }
    fn spawn_stream(&self, argv: &[OsString]) -> Result<Stream, String> {
        self.argvs.lock().unwrap().push(strs(argv));
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        drop(self.gate.lock().unwrap());
        self.queue
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| "no child was queued".to_string())
    }
}

/// OpenSSH's `sftp-server` where this system keeps it; it speaks on its
/// stdin and stdout, so it needs no network.
pub fn sftp_server() -> Option<PathBuf> {
    [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
        r"C:\Windows\System32\OpenSSH\sftp-server.exe",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.is_file())
}

/// A session of the server `fs`, as `establish` would make it.
pub fn sftp_session(cmd: Arc<FakeCmd>, fs: &crate::sftp_fake::FakeFs) -> Arc<RemoteSession> {
    let again = fs.clone();
    cmd.serve_sftp(move || again.connect());
    sftp_session_on(cmd, fs)
}

/// The same over any runner (it opens no other connection by itself).
pub fn sftp_session_on(cmd: Arc<dyn Cmd>, fs: &crate::sftp_fake::FakeFs) -> Arc<RemoteSession> {
    let home = fs.home.as_bytes().to_vec();
    let windows = fs.home.as_bytes().get(2) == Some(&b':');
    let target = session(FakeCmd::new(|_| ok(""))).target.clone();
    let conn = fs.connect().unwrap();
    Arc::new(RemoteSession::new_sftp(
        "win".into(),
        target,
        cmd,
        conn,
        windows,
        home,
    ))
}

/// Who connects to `server`; `None`: nobody within a minute.
pub(crate) fn accepted(server: &std::net::TcpListener) -> Option<std::net::TcpStream> {
    server.set_nonblocking(true).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < end {
        if let Ok((client, _)) = server.accept() {
            return Some(client);
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    None
}

#[cfg(unix)]
const PROGRAMS: &str = ".programs-of-the-test";

/// The script `text` as the program `name` of a [`LocalSh`] with the home
/// folder `home`: this machine may not have it.
#[cfg(unix)]
pub fn server_program(home: &std::path::Path, name: &str, text: &str) {
    std::fs::create_dir_all(home.join(PROGRAMS)).unwrap();
    program(&home.join(PROGRAMS).join(name), text);
}

/// A program of the test's own: the script `text` of `sh`. It says nothing
/// that matters to `--version`, and can be started when this returns: another
/// test that forks may hold the file open for writing until its own `exec`.
#[cfg(unix)]
pub fn program(at: &std::path::Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(at, format!("#!/bin/sh\n{text}\n")).unwrap();
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
    let start = std::time::Instant::now();
    loop {
        match std::process::Command::new(at).arg("--version").output() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                assert!(start.elapsed() < Duration::from_secs(30), "{at:?}: {e}");
                std::thread::sleep(Duration::from_millis(5));
            }
            other => return drop(other.unwrap()),
        }
    }
}
