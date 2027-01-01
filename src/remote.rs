//! Remote (ssh/scp) support, pure part: OS detection, listing parser and
//! command-vector builders. Nothing here spawns processes.
//!
//! Decisions:
//! - Special files (fifo/socket/device) are `RemoteKind::Special`; `to_entry`
//!   maps them to `EntryKind::File` (panel has no special kind yet).
//! - `RemoteOs::Other` uses the GNU `find -printf` path.
//! - BSD listing prints the name via `printf '%s\0'` instead of `stat %N`
//!   (which appends ` -> target` for symlinks), so the record layout is the
//!   same as Linux: `kind \t size \t mtime \t perm \t name \0`.
//! - Symlinks carry `target_is_dir` (`find %Y` / `stat -L -f %HT`), so the
//!   record layout is `kind \t size \t mtime \t perm \t target-kind \t name \0`.
//! - scp: OpenSSH >= 9.0 speaks SFTP by default, where the remote path is not
//!   shell-interpreted (quotes would be literal) but glob characters in a
//!   *source* path are still expanded. See [`ScpMode`].
//! - ssh commands put `--` before the host; scp hosts starting with `-` are
//!   rejected.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::panel::{Entry, EntryKind};
use crate::platform::{os_bytes, os_from_bytes};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteOs {
    Linux,
    /// macOS / FreeBSD and friends (`stat -f`).
    Bsd,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    pub host: String,
    pub port: Option<u16>,
    pub control_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteKind {
    Dir,
    File,
    Symlink,
    /// fifo, socket, char/block device, door, ...
    Special,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub name: OsString,
    pub kind: RemoteKind,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    pub mode: u32,
    /// Symlinks only: the target is a directory (false if unknown/dangling).
    pub target_is_dir: bool,
}

pub enum Endpoint<'a> {
    Local(&'a Path),
    Remote(&'a SshTarget, &'a [u8]),
}

/// Detect the remote OS from `uname -s` output (first line is used).
pub fn parse_uname(out: &str) -> RemoteOs {
    let name = out.lines().next().unwrap_or("").trim();
    match name {
        "Linux" => RemoteOs::Linux,
        "Darwin" | "FreeBSD" | "OpenBSD" | "NetBSD" | "DragonFly" => RemoteOs::Bsd,
        other => RemoteOs::Other(other.to_string()),
    }
}

/// POSIX single-quote raw bytes.
pub fn sh_quote(s: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(s.len() + 2);
    o.push(b'\'');
    for &b in s {
        if b == b'\'' {
            o.extend_from_slice(b"'\\''");
        } else {
            o.push(b);
        }
    }
    o.push(b'\'');
    o
}

/// `script` as a command every login shell hands to `sh` unchanged (sh,
/// bash, zsh, dash, fish, csh, tcsh): `ssh` runs the remote command with
/// the user's login shell, and [`sh_quote`] is POSIX quoting (fish reads
/// `\'` and `\\` inside single quotes, csh expands `!` there and refuses
/// a newline). So the script travels as one single-quoted word holding
/// only plain ASCII: every other byte (quotes, `\`, `!`, `%`, `$`, control
/// and non-ASCII bytes) as a `printf` octal escape, which `sh` turns back
/// into the script and runs: `sh -c 'eval "$(printf "...")"'`. A script
/// whose last bytes are newlines loses them (they end no command).
pub fn login_safe(script: &[u8]) -> Vec<u8> {
    // `sh` drops a NUL a printf makes (ksh cuts the script there): a path
    // holding one would name another file. No command may hold one; one
    // that does runs nothing.
    if script.contains(&0) {
        return LOGIN_SAFE_NUL.to_vec();
    }
    let mut o = Vec::with_capacity(script.len() + 32);
    o.extend_from_slice(LOGIN_SAFE_HEAD);
    for &b in script {
        if login_plain(b) {
            o.push(b);
        } else {
            o.extend_from_slice(format!("\\{b:03o}").as_bytes());
        }
    }
    o.extend_from_slice(LOGIN_SAFE_TAIL);
    o
}

/// What [`login_safe`] sends for a script holding a NUL.
const LOGIN_SAFE_NUL: &[u8] = b"sh -c 'echo hdir: NUL in a remote command >&2; exit 125'";

const LOGIN_SAFE_HEAD: &[u8] = b"sh -c 'eval \"$(printf \"";
const LOGIN_SAFE_TAIL: &[u8] = b"\")\"'";

/// A byte [`login_safe`] keeps as it is: plain to every login shell inside
/// single quotes, to `sh` inside double quotes, and to `printf`.
fn login_plain(b: u8) -> bool {
    (b' '..=b'~').contains(&b) && !b"'\"\\$`!%".contains(&b)
}

/// The longest command [`login_safe`] may make for one `ssh` call: Linux
/// takes one argument of at most 128 KiB (`MAX_ARG_STRLEN`), and `sshd`
/// passes the command as one (`shell -c CMD`).
pub const WRAPPED_BUDGET: usize = 100 * 1024;

/// How long [`login_safe`] makes `script`.
pub fn login_safe_len(script: &[u8]) -> usize {
    LOGIN_SAFE_HEAD.len()
        + LOGIN_SAFE_TAIL.len()
        + script
            .iter()
            .map(|&b| if login_plain(b) { 1 } else { 4 })
            .sum::<usize>()
}

/// `items` in runs, each with the command `build` makes of it short enough
/// once wrapped ([`WRAPPED_BUDGET`]); in order, none left out. An item too
/// long for any command goes alone (the server refuses it).
pub fn batches<'a>(items: &[&'a [u8]], build: impl Fn(&[&[u8]]) -> Vec<u8>) -> Vec<Vec<&'a [u8]>> {
    // a command grows by the same for an item whatever else it holds
    let base = login_safe_len(&build(&[]));
    let mut out: Vec<Vec<&[u8]>> = Vec::new();
    let mut len = base;
    for &item in items {
        // what one more of it adds (with the separator it brings)
        let one = login_safe_len(&build(&[item]));
        let cost = login_safe_len(&build(&[item, item])) - one;
        let first = one - base;
        match out.last_mut() {
            Some(run) if len + cost <= WRAPPED_BUDGET => {
                run.push(item);
                len += cost;
            }
            _ => {
                out.push(vec![item]);
                len = base + first;
            }
        }
    }
    out
}

/// The script inside a [`login_safe`] command (for the tests' fake
/// servers, which read what was asked).
pub fn login_unwrap(cmd: &[u8]) -> Option<Vec<u8>> {
    let body = cmd
        .strip_prefix(LOGIN_SAFE_HEAD)?
        .strip_suffix(LOGIN_SAFE_TAIL)?;
    let mut o = Vec::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        if body[i] == b'\\' {
            let d = std::str::from_utf8(body.get(i + 1..i + 4)?).ok()?;
            o.push(u8::from_str_radix(d, 8).ok()?);
            i += 4;
        } else {
            o.push(body[i]);
            i += 1;
        }
    }
    Some(o)
}

/// Exit code of [`follow_cmd`] for a path that exists but is not a regular
/// file (a folder, a FIFO, a device).
pub const FOLLOW_NOT_FILE: i32 = 91;
/// Exit code of [`follow_cmd`] for a regular file that cannot be read.
pub const FOLLOW_NOT_READABLE: i32 = 92;
/// The one line [`follow_cmd`] prints on stderr once it is going to follow:
/// an empty file prints nothing on stdout, so this is the sign that it
/// started.
pub const FOLLOW_READY: &str = "hdir-follow-ready";
/// Printed after [`FOLLOW_READY`] when the file is not there (yet): the BSD
/// `tail -F` (macOS) waits for it without a word.
pub const FOLLOW_MISSING: &str = "hdir-follow-missing";

/// The most bytes the follow starts with (the end of the file): a file with
/// almost no newlines would send all of itself for its last 200 lines.
pub const FOLLOW_FIRST_MAX: usize = 262_144;

/// Wrap `cmd` so that it ends when the script's stdin closes (HDIR-252).
/// sshd sends no SIGHUP when the local ssh is killed, so a quiet program
/// would stay on the server until its next write hit EPIPE. The watcher holds
/// stdin on fd 3: `read` is a builtin, so no helper process is left when the
/// watcher is killed after the program ended by itself. The script exits with
/// the program's status (143 once the watcher killed it).
///
/// `cmd` must be ONE simple command (words and quoted words, no top-level
/// `;`, `&`, `|`, newline; no `VAR=x` prefix: put it before). It runs as
/// `( exec cmd )`, so `$p` is the program itself and the kill reaches it.
/// A compound command would make `exec` fail or `$p` the wrong process;
/// debug builds panic on one.
pub fn until_stdin_closes(cmd: &[u8]) -> Vec<u8> {
    debug_assert!(
        !has_top_level_separator(cmd),
        "one simple command: {}",
        String::from_utf8_lossy(cmd)
    );
    cat(&[
        b"exec 3<&0; ( exec ",
        cmd,
        b" ) & p=$!; { while read -r x <&3; do :; done; kill $p; } >/dev/null 2>&1 & \
c=$!; wait $p; r=$?; kill $c 2>/dev/null; exit $r",
    ])
}

/// A `;`, `&`, `|`, `(`, `)`, `` ` `` or newline outside quotes (also `$(`).
fn has_top_level_separator(cmd: &[u8]) -> bool {
    let mut quote = 0u8;
    let mut i = 0;
    while i < cmd.len() {
        let c = cmd[i];
        match quote {
            b'\'' => {
                if c == b'\'' {
                    quote = 0;
                }
            }
            b'"' => match c {
                b'"' => quote = 0,
                b'\\' => i += 1,
                b'`' => return true,
                b'$' if cmd.get(i + 1) == Some(&b'(') => return true,
                _ => {}
            },
            _ => match c {
                b'\'' | b'"' => quote = c,
                b'\\' => i += 1,
                b';' | b'&' | b'|' | b'(' | b')' | b'`' | b'\n' => return true,
                _ => {}
            },
        }
        i += 1;
    }
    false
}

/// The remote command that follows `path` (`tail -F` of the last 200 lines,
/// at most [`FOLLOW_FIRST_MAX`] bytes).
/// It needs ssh's stdin to be a pipe that is held open and never written to:
/// closing it is the stop signal, so nothing stays behind on the server
/// whether ssh is killed, its stdin is closed or `tail` dies.
pub fn follow_cmd(path: &[u8]) -> Vec<u8> {
    let q = sh_quote(path);
    // a file that is not there (yet) is waited for, like `tail -F` does;
    // only what is there and cannot be followed is refused, before tail
    let script = cat(&[
        b"if [ -e ",
        &q,
        b" ] && [ ! -f ",
        &q,
        format!(" ]; then exit {FOLLOW_NOT_FILE}; fi; if [ -f ").as_bytes(),
        &q,
        b" ] && [ ! -r ",
        &q,
        format!(" ]; then exit {FOLLOW_NOT_READABLE}; fi; echo {FOLLOW_READY} >&2; [ -e ")
            .as_bytes(),
        &q,
        format!(" ] || echo {FOLLOW_MISSING} >&2; ").as_bytes(),
        // once tail is over its pid may be another process: the waiting
        // group must not signal it later (see `until_stdin_closes`)
        b"LC_ALL=C; export LC_ALL; ",
        // the first output: the last 200 lines, but at most the last
        // FOLLOW_FIRST_MAX bytes. The probe reads only the end of the file
        // (`tail -c N`, `tail -n N`, `wc -c`: POSIX-ish, also BusyBox and
        // BSD); its size then starts the follow (`tail -c SIZE -F`). If the
        // probe fails or finds nothing, the lines are the fallback.
        b"a='-n 200'; if [ -f ",
        &q,
        format!(" ]; then n=$(tail -c {FOLLOW_FIRST_MAX} -- ").as_bytes(),
        &q,
        b" 2>/dev/null | tail -n 200 | wc -c); n=$((n + 0)); \
[ \"$n\" -gt 0 ] && a=\"-c $n\"; fi; ",
        &until_stdin_closes(&cat(&[b"tail $a -F -- ", &q])),
    ]);
    cat(&[b"sh -c ", &sh_quote(&script)])
}

fn os(s: &str) -> OsString {
    OsString::from(s)
}

/// The `ControlPath` of a connection that must not share: ssh's own word.
const NO_SHARING: &str = "none";

/// Whether `t` goes through a ControlMaster. An empty control path means
/// none (Windows OpenSSH has no ControlMaster) and [`NO_SHARING`] that this
/// connection must do without: every command is its own connection then, so
/// key authentication (ssh-agent) is needed.
pub fn uses_master(t: &SshTarget) -> bool {
    !t.control_path.as_os_str().is_empty() && t.control_path.as_os_str() != NO_SHARING
}

impl SshTarget {
    /// This target for a connection that shares nothing, whatever the ssh
    /// config says.
    pub fn without_sharing(&self) -> SshTarget {
        SshTarget {
            control_path: NO_SHARING.into(),
            ..self.clone()
        }
    }
}

/// `-o ControlPath=...`, when `t` names one (`none` too).
fn control_args(t: &SshTarget, v: &mut Vec<OsString>) {
    if !t.control_path.as_os_str().is_empty() {
        v.push(os("-o"));
        v.push(control_opt(t));
    }
}

fn control_opt(t: &SshTarget) -> OsString {
    let mut o = OsString::from("ControlPath=");
    o.push(&t.control_path);
    o
}

fn port_args(port: Option<u16>, flag: &str, v: &mut Vec<OsString>) {
    if let Some(p) = port {
        v.push(os(flag));
        v.push(OsString::from(p.to_string()));
    }
}

/// Options that keep a dead network from hanging ssh forever.
fn net_opts(v: &mut Vec<OsString>) {
    for o in [
        "ConnectTimeout=10",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=2",
    ] {
        v.push(os("-o"));
        v.push(os(o));
    }
}

/// `ssh` argv that starts the persistent master connection. Without a
/// master: one interactive login (host key, agent) that just exits.
pub fn master_argv(t: &SshTarget) -> Vec<OsString> {
    if !uses_master(t) {
        let mut v = vec![os("ssh")];
        control_args(t, &mut v);
        net_opts(&mut v);
        port_args(t.port, "-p", &mut v);
        v.push(os("--"));
        v.push(os(&t.host));
        v.push(os("exit 0"));
        return v;
    }
    let mut v = vec![
        os("ssh"),
        os("-o"),
        os("ControlMaster=yes"),
        os("-o"),
        os("ControlPersist=10m"),
        os("-o"),
        control_opt(t),
    ];
    net_opts(&mut v);
    port_args(t.port, "-p", &mut v);
    v.push(os("-fN"));
    v.push(os("--"));
    v.push(os(&t.host));
    v
}

/// `ssh -G` argv: print the settings for `t` without connecting, to learn
/// the path that `%C` in the `ControlPath` stands for.
pub fn config_argv(t: &SshTarget) -> Vec<OsString> {
    let mut v = vec![os("ssh"), os("-G")];
    control_args(t, &mut v);
    port_args(t.port, "-p", &mut v);
    v.push(os("--"));
    v.push(os(&t.host));
    v
}

/// `ssh -O check` argv (is the master alive?). Without a master: can a
/// non-interactive login run a command?
pub fn check_argv(t: &SshTarget) -> Vec<OsString> {
    if !uses_master(t) {
        return exec_argv(t, b"exit 0");
    }
    let mut v = vec![os("ssh"), os("-O"), os("check"), os("-o"), control_opt(t)];
    net_opts(&mut v);
    port_args(t.port, "-p", &mut v);
    v.push(os("--"));
    v.push(os(&t.host));
    v
}

/// `ssh -t` argv that runs `cmd` in `cwd` on the host, on a terminal, over
/// the master. The command is wrapped in a brace group so a `;` or a trailing
/// comment in it cannot escape the `cd` guard. Unlike [`exec_argv`] there is
/// no `BatchMode`: the command itself may prompt.
pub fn remote_shell_argv(t: &SshTarget, cwd: &[u8], cmd: &str) -> Vec<OsString> {
    tty_argv(t, cwd, cmd.as_bytes(), b" && {\n")
}

/// `ssh -t` argv that opens the user's own login shell on the host, in `cwd`
/// (HDIR-349). A folder that is gone is said there and the shell starts in
/// the login folder: an exit status could not tell it from an `exit` typed in
/// the shell.
pub fn remote_login_shell_argv(t: &SshTarget, cwd: &[u8]) -> Vec<OsString> {
    tty_login_argv(t, &login_shell_script(cwd))
}

/// The same for the shell in a panel (HDIR-406): it first tells hdir which
/// process it is, and `ssh` keeps no key for itself (`~` and then Ctrl+Z
/// would stop it where no shell can go on with it).
pub fn remote_panel_shell_argv(t: &SshTarget, cwd: &[u8], truecolor: bool) -> Vec<OsString> {
    let colours: &[u8] = if truecolor {
        b"COLORTERM=truecolor; export COLORTERM; "
    } else {
        b""
    };
    let report = crate::shellpane::server::report_script();
    let script = cat(&[report, colours, &login_shell_script(cwd)]);
    let mut argv = tty_login_argv(t, &script);
    argv.splice(1..1, [os("-e"), os("none")]);
    argv
}

fn login_shell_script(cwd: &[u8]) -> Vec<u8> {
    let shown = crate::compare_view::sanitize(&String::from_utf8_lossy(cwd));
    let gone = crate::tr!(
        "서버에서 폴더를 열 수 없음: {shown}. 로그인 폴더에서 엽니다",
        "Cannot open the folder on the server: {shown}. Opening in the login folder"
    );
    cat(&[
        b"cd -- ",
        &sh_quote(cwd),
        b" || { printf '%s\\n' ",
        &sh_quote(gone.as_bytes()),
        b"; cd; }; ",
        crate::subshell::ENV.as_bytes(),
        b"=1; export ",
        crate::subshell::ENV.as_bytes(),
        b"; exec \"${SHELL:-/bin/sh}\" -l",
    ])
}

/// Like [`remote_shell_argv`], but a `cwd` that is gone does not stop the
/// command: it runs from the login folder (a monitor has no use for the
/// folder).
pub fn remote_tty_argv(t: &SshTarget, cwd: &[u8], cmd: &str) -> Vec<OsString> {
    remote_tty_argv_bytes(t, cwd, cmd.as_bytes())
}

/// [`remote_tty_argv`] for a command that holds a path as it is on the
/// server (not always UTF-8).
pub fn remote_tty_argv_bytes(t: &SshTarget, cwd: &[u8], cmd: &[u8]) -> Vec<OsString> {
    tty_argv(t, cwd, cmd, b" 2>/dev/null; {\n")
}

fn tty_argv(t: &SshTarget, cwd: &[u8], cmd: &[u8], join: &[u8]) -> Vec<OsString> {
    let script = cat(&[b"cd -- ", &sh_quote(cwd), join, cmd, b"\n}"]);
    tty_login_argv(t, &script)
}

/// `ssh -t` argv that has the host's `sh` run `script` on a terminal.
fn tty_login_argv(t: &SshTarget, script: &[u8]) -> Vec<OsString> {
    let mut v = vec![os("ssh")];
    control_args(t, &mut v);
    net_opts(&mut v);
    port_args(t.port, "-p", &mut v);
    v.push(os("-t"));
    v.push(os("--"));
    v.push(os(&t.host));
    v.push(os_from_bytes(login_safe(script)));
    v
}

/// Run one remote command over the master; the command is a single argv item.
pub fn exec_argv(t: &SshTarget, remote_cmd: &[u8]) -> Vec<OsString> {
    let mut v = vec![os("ssh")];
    control_args(t, &mut v);
    v.push(os("-o"));
    v.push(os("BatchMode=yes"));
    net_opts(&mut v);
    port_args(t.port, "-p", &mut v);
    v.push(os("--"));
    v.push(os(&t.host));
    v.push(os_from_bytes(login_safe(remote_cmd)));
    v
}

/// `ssh` argv that speaks SFTP on its stdin and stdout (the server's `sftp`
/// subsystem), over the master when there is one.
pub fn sftp_argv(t: &SshTarget) -> Vec<OsString> {
    let mut v = vec![os("ssh")];
    control_args(t, &mut v);
    // it is ended with its process group: it must not become the master of
    // others (`ControlMaster auto` in the user's own config)
    for o in ["ControlMaster=no", "BatchMode=yes"] {
        v.push(os("-o"));
        v.push(os(o));
    }
    net_opts(&mut v);
    port_args(t.port, "-p", &mut v);
    v.push(os("-s"));
    v.push(os("--"));
    v.push(os(&t.host));
    v.push(os("sftp"));
    v
}

/// `ssh` argv that runs `command` on a Windows server, whatever its login
/// shell is: the command must be one that cmd and PowerShell read alike (see
/// [`crate::monitor_windows::sample_cmd`]). Not [`exec_argv`], whose wrapper
/// is for a server with `sh`.
pub fn windows_argv(t: &SshTarget, command: &str) -> Vec<OsString> {
    let mut v = sftp_argv(t);
    // `-s -- host sftp`
    let at = v.len() - 4;
    v.remove(at);
    v.pop();
    v.push(os(command));
    v
}

pub(crate) fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// Remote shell command that prints NUL-terminated listing records. It fails
/// with a reason when the folder cannot be read.
pub fn list_cmd(os: &RemoteOs, dir: &[u8], show_hidden: bool) -> Vec<u8> {
    let q = sh_quote(dir);
    match os {
        RemoteOs::Bsd => {
            let globs: &[u8] = if show_hidden { b"* .[!.]* ..?*" } else { b"*" };
            // (a glob finds nothing in a folder that may be entered but not
            // read: where it found nothing, `ls` tells whether that is so)
            cat(&[
                b"cd -- ",
                &q,
                b" && n= && for f in ",
                globs,
                b"; do [ -e \"$f\" ] || [ -L \"$f\" ] || continue; n=1; \
t=$(stat -L -f %HT -- \"./$f\" 2>/dev/null) || t=; \
stat -n -f '%HT%t%z%t%m%t%Lp%t' -- \"./$f\" && printf '%s\\t%s\\0' \"$t\" \"$f\"; done \
&& { [ -n \"$n\" ] || LC_ALL=C ls -f . >/dev/null; }",
            ])
        }
        _ => {
            let filter: &[u8] = if show_hidden { b"" } else { b" ! -name '.*'" };
            cat(&[
                b"cd -- ",
                &q,
                b" && find . -mindepth 1 -maxdepth 1",
                filter,
                b" -printf '%y\\t%s\\t%T@\\t%m\\t%Y\\t%P\\0'",
            ])
        }
    }
}

fn parse_kind(os: &RemoteOs, f: &[u8]) -> Option<RemoteKind> {
    use RemoteKind::*;
    match os {
        RemoteOs::Bsd => Some(match f {
            b"Directory" => Dir,
            b"Regular File" => File,
            b"Symbolic Link" => Symlink,
            b"Fifo File" | b"Socket" | b"Character Device" | b"Block Device" | b"Whiteout File" => {
                Special
            }
            _ => return None,
        }),
        _ => Some(match f {
            b"d" => Dir,
            b"f" => File,
            b"l" => Symlink,
            b"p" | b"s" | b"c" | b"b" | b"D" => Special,
            _ => return None,
        }),
    }
}

fn parse_mtime(f: &[u8]) -> Option<SystemTime> {
    let t = std::str::from_utf8(f).ok()?;
    let (secs, frac) = t.split_once('.').unwrap_or((t, ""));
    let secs: u64 = secs.parse().ok()?;
    let mut digits: String = frac.chars().take(9).collect();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    while digits.len() < 9 {
        digits.push('0');
    }
    let nanos: u32 = digits.parse().ok()?;
    Some(UNIX_EPOCH + Duration::new(secs, nanos))
}

fn parse_record(os: &RemoteOs, rec: &[u8]) -> Option<RemoteEntry> {
    let mut it = rec.splitn(6, |&b| b == b'\t');
    let kind = parse_kind(os, it.next()?)?;
    let size: u64 = std::str::from_utf8(it.next()?).ok()?.parse().ok()?;
    let mtime = parse_mtime(it.next()?);
    let mode = u32::from_str_radix(std::str::from_utf8(it.next()?).ok()?, 8).ok()?;
    let target_is_dir = matches!(it.next()?, b"d" | b"Directory") && kind == RemoteKind::Symlink;
    let name = it.next()?;
    if name.is_empty() || mode > 0o7777 {
        return None;
    }
    Some(RemoteEntry {
        name: os_from_bytes(name.to_vec()),
        kind,
        size,
        mtime,
        mode,
        target_is_dir,
    })
}

/// Parse NUL-separated records; returns entries and the malformed count.
pub fn parse_listing(os: &RemoteOs, out: &[u8]) -> (Vec<RemoteEntry>, usize) {
    let mut recs: Vec<&[u8]> = out.split(|&b| b == 0).collect();
    if recs.last().is_some_and(|r| r.is_empty()) {
        recs.pop(); // terminator after the last record
    }
    let mut entries = Vec::new();
    let mut bad = 0;
    for r in recs {
        match parse_record(os, r) {
            Some(e) => entries.push(e),
            None => bad += 1,
        }
    }
    (entries, bad)
}

pub fn head_cmd(path: &[u8], max: usize) -> Vec<u8> {
    cat(&[format!("head -c {max} -- ").as_bytes(), &sh_quote(path)])
}

/// Exit codes of [`preview_cmd`] for things that are not regular files.
/// A directory preview counts at most this many entries (like the local one).
pub const REMOTE_DIR_CAP: usize = 10_000;
pub const PREVIEW_DIR: i32 = 20;
pub const PREVIEW_SPECIAL: i32 = 21;
pub const PREVIEW_MISSING: i32 = 22;
pub const PREVIEW_BROKEN: i32 = 23;

/// `stat` size flags of `os` (symlinks followed, so a link reports its
/// target's size like `head` reads it).
fn stat_size_args(os: &RemoteOs) -> &'static str {
    match os {
        RemoteOs::Bsd => "stat -L -f %z --",
        RemoteOs::Linux | RemoteOs::Other(_) => "stat -L -c %s --",
    }
}

/// One round trip for a preview: a directory exits [`PREVIEW_DIR`], other
/// non-regular files (fifo, device, socket: `head` could block) exit
/// [`PREVIEW_SPECIAL`]; a regular file prints its size (`stat`, not `wc -c`,
/// which would read the whole file) and a newline, then the first `max`
/// bytes (`head -c`). Symlinks are followed.
pub fn preview_cmd(os: &RemoteOs, path: &[u8], max: usize) -> Vec<u8> {
    preview_cmd_capped(os, path, max, REMOTE_DIR_CAP)
}

/// [`preview_cmd`] counting at most `cap` directory entries (tests use a
/// small cap).
pub(crate) fn preview_cmd_capped(os: &RemoteOs, path: &[u8], max: usize, cap: usize) -> Vec<u8> {
    let q = sh_quote(path);
    cat(&[
        b"if [ -d ",
        &q,
        b" ]; then cd -- ",
        &q,
        b" || exit 1; [ -r . ] || { echo 'permission denied' >&2; exit 1; }; ",
        format!(
            "{{ s=$( {{ {{ find . ! -name . -prune -print0; echo $? >&3; }} \
             | LC_ALL=C tr -dc '\\000' | head -c {} | wc -c >&4; }} 3>&1 ); }} 4>&1; \
             case $s in 0|141|269) exit {PREVIEW_DIR};; esac; \
             echo 'cannot list the directory' >&2; exit 1; elif [ -f ",
            cap + 1
        )
        .as_bytes(),
        &q,
        format!(" ]; then n=$({} ", stat_size_args(os)).as_bytes(),
        &q,
        b") || exit 1; printf '%s\\n' $n; ",
        &head_cmd(path, max),
        b"; elif [ -e ",
        &q,
        format!(" ]; then exit {PREVIEW_SPECIAL}; elif [ -L ").as_bytes(),
        &q,
        format!(" ]; then exit {PREVIEW_BROKEN}; else exit {PREVIEW_MISSING}; fi").as_bytes(),
    ])
}

/// Exit code of [`resolve_link_cmd`] when `path` is a symlink whose target
/// could not be resolved (fail-closed for `.env` masking).
pub const LINK_UNRESOLVED: i32 = 2;

/// Resolve a remote symlink target (full chain via `readlink -f`) on POSIX
/// servers. Exits 0 with empty stdout when `path` is not a symlink; prints the
/// canonical target path (one line) and exits 0 when resolved; exits
/// [`LINK_UNRESOLVED`] when `path` is a symlink whose full chain cannot be
/// resolved (including servers without `readlink -f`), so callers fail closed.
pub fn resolve_link_cmd(path: &[u8]) -> Vec<u8> {
    let q = sh_quote(path);
    cat(&[
        b"if [ -L ",
        &q,
        b" ]; then readlink -f -- ",
        &q,
        format!(" 2>/dev/null || exit {LINK_UNRESOLVED}; fi").as_bytes(),
    ])
}

pub fn mkdir_cmd(path: &[u8]) -> Vec<u8> {
    cat(&[b"mkdir -- ", &sh_quote(path)])
}

pub fn mv_cmd(from: &[u8], to: &[u8], no_clobber: bool) -> Vec<u8> {
    let head: &[u8] = if no_clobber { b"mv -n -- " } else { b"mv -- " };
    cat(&[head, &sh_quote(from), b" ", &sh_quote(to)])
}

pub fn rm_cmd(paths: &[&[u8]]) -> Vec<u8> {
    let mut o = b"rm -rf --".to_vec();
    for p in paths {
        o.push(b' ');
        o.extend_from_slice(&sh_quote(p));
    }
    o
}

/// Exit code of [`rename_cmd`] when the target already exists.
pub const RENAME_EXISTS: i32 = 17;

/// Rename without replacing. The target is checked in the same remote command
/// as the move, and `mv -n` refuses to clobber a target that appears between
/// the check and the move. This is as close to an atomic no-replace rename as
/// plain POSIX tools get: there is still a tiny race window, unlike the local
/// `renameat2`/`link` based rename. Many an `mv -n` exits 0 without moving
/// when it loses that race: an item that is still there was not renamed.
pub fn rename_cmd(from: &[u8], to: &[u8]) -> Vec<u8> {
    let there = |p: &[u8]| {
        let q = sh_quote(p);
        let exit = format!(" ]; then exit {RENAME_EXISTS}; fi");
        cat(&[b"if [ -e ", &q, b" ] || [ -L ", &q, exit.as_bytes()])
    };
    cat(&[
        &there(to),
        b"; mv -n -- ",
        &sh_quote(from),
        b" ",
        &sh_quote(to),
        b" || exit $?; ",
        &there(from),
    ])
}

/// Exit codes of [`delete_cmd`].
pub const DELETE_NO_HOME: i32 = 40;
pub const DELETE_NO_CWD: i32 = 41;
pub const DELETE_PROTECTED: i32 = 42;

/// One script that deletes `names` (plain child names) of `cwd` with
/// `rm -rf --`, after checking on the host with *physical* paths (`pwd -P`)
/// that no target is `/`, the home directory or an ancestor of it. `cwd` is
/// resolved first, so reaching the home through a symlinked directory is
/// caught; a target that is itself a symlink is removed as a link, so its
/// parent (the physical cwd) is what gets resolved. Nothing is removed when
/// the home or cwd cannot be resolved ([`DELETE_NO_HOME`], [`DELETE_NO_CWD`])
/// or a target is protected ([`DELETE_PROTECTED`]). Every `$(pwd -P)` is
/// followed by a sentinel (`echo x`, stripped with `${v%?x}`) so a path
/// ending in a newline keeps it. The `rm` ends when stdin closes
/// ([`until_stdin_closes`]): what was stopped here stops there.
pub fn delete_cmd(cwd: &[u8], names: &[&[u8]]) -> Vec<u8> {
    let list = names
        .iter()
        .map(|n| sh_quote(n))
        .collect::<Vec<_>>()
        .join(&b' ');
    cat(&[
        &delete_check_cmd(cwd, names),
        // (not 1: that is `rm`'s, and may mean that some of it is gone)
        b"cd -- \"$c\" || exit 41\n",
        &until_stdin_closes(&cat(&[b"rm -rf -- ", &list])),
    ])
}

/// The checks of [`delete_cmd`] alone (same exit codes), removing nothing:
/// run over every name first when they take more than one command, so a
/// protected name anywhere stops the delete before anything is gone.
pub fn delete_check_cmd(cwd: &[u8], names: &[&[u8]]) -> Vec<u8> {
    let list = names
        .iter()
        .map(|n| sh_quote(n))
        .collect::<Vec<_>>()
        .join(&b' ');
    cat(&[
        b"[ -n \"$HOME\" ] || exit 40\n",
        b"h=$(cd -- \"$HOME\" 2>/dev/null && pwd -P && echo x) || exit 40; h=${h%?x}\n",
        b"c=$(cd -- ",
        &sh_quote(cwd),
        b" && pwd -P && echo x) || exit 41; c=${c%?x}\n",
        b"for n in ",
        &list,
        b"; do\n",
        b"  case $c in /) t=/$n;; *) t=$c/$n;; esac\n",
        b"  [ \"$t\" != / ] || exit 42\n",
        b"  case \"$h/\" in \"$t\"/*) echo 'refusing to delete the home directory or a parent of it' >&2; exit 42;; esac\n",
        b"done\n",
    ])
}

/// Prints the physical path of `path` with its final symlinks followed
/// (portable `readlink -f`: a manual loop, 40 levels at most), NUL-terminated;
/// fails unless it names a regular file. Like [`delete_cmd`], command
/// substitutions carry a sentinel so trailing newlines survive.
pub fn resolve_cmd(path: &[u8]) -> Vec<u8> {
    cat(&[
        b"p=",
        &sh_quote(path),
        b"; n=0\n\
          while [ -L \"$p\" ]; do\n  \
          n=$((n+1)); [ \"$n\" -le 40 ] || { echo 'too many levels of symbolic links' >&2; exit 1; }\n  \
          l=$(readlink -- \"$p\"; echo x); l=${l%x}; l=${l%?}\n  \
          case $l in /*) p=$l;; *) p=${p%/*}/$l;; esac\n\
          done\n\
          d=${p%/*}; [ -n \"$d\" ] || d=/; b=${p##*/}\n\
          d=$(cd -- \"$d\" && pwd -P && echo x) || exit 1; d=${d%?x}\n\
          if [ \"$d\" = / ]; then p=/$b; else p=$d/$b; fi\n\
          [ -f \"$p\" ] || { echo 'not a regular file' >&2; exit 1; }\n\
          printf '%s\\0' \"$p\"",
    ])
}

/// [`mktemp_cmd`] exit code: the directory is writable by other users (group
/// or others) and
/// not sticky, so they could swap the temp file for a symlink before scp
/// writes through it. Nothing is created.
pub const UNSAFE_DIR: i32 = 37;

/// Creates an exclusive (mode 600) temp file `<dir>/.hdir-edit.XXXXXX` with
/// `mktemp` and prints its path, NUL-terminated. Unless the directory is
/// sticky and owned by the user or root, it refuses ([`UNSAFE_DIR`]) one that
/// others can write, or that its group can write unless that group is the
/// user's exclusive private group (primary group named after the user, no
/// members, nobody else's primary group: the Debian/Ubuntu default with
/// umask 002). Anything that cannot be checked is refused too.
pub fn mktemp_cmd(os: &RemoteOs, dir: &[u8]) -> Vec<u8> {
    let mut d = dir.to_vec();
    while d.len() > 1 && d.ends_with(b"/") {
        d.pop();
    }
    let mut template = d.clone();
    if template != b"/" {
        template.push(b'/');
    }
    template.extend_from_slice(b".hdir-edit.XXXXXX");
    cat(&[
        &safe_dirs_check(os, &sh_quote(&d)),
        b"t=$(mktemp ",
        &sh_quote(&template),
        b") || exit 1; printf '%s\\0' \"$t\"",
    ])
}

/// Shell that exits [`UNSAFE_DIR`] unless every directory from `start` (a
/// shell word naming an absolute, physical path) up to `/` is safe to
/// create a private temp entry in (see [`mktemp_cmd`] for the rules). Uses
/// the variables `me c o a l m k w g u e p` and the function `chk`. Exits 1
/// when a check itself fails.
pub fn safe_dirs_check(os: &RemoteOs, start: &[u8]) -> Vec<u8> {
    let gid = stat_gid_args(os);
    // An ACL that may grant writes: Linux shows any ACL as a trailing '+'
    // (the group bits are then only the mask); macOS lists the entries with
    // `ls -lde`, and only "allow" entries that add or delete names count.
    // Other BSDs (no `-e`) fall back to the '+' check.
    let acl = match os {
        RemoteOs::Bsd => {
            "if a=$(ls -lde -- \"$1\" 2>/dev/null); then \
             l=$(printf '%s\\n' \"$a\" | sed 1d) || exit 1; \
             m=$(printf '%s\\n' \"$l\" | grep -E ' allow .*(add_file|add_subdirectory|delete_child|write)'); \
             [ $? -le 1 ] || exit 1; [ -z \"$m\" ] || exit {UNSAFE_DIR}; \
             else a=$(ls -ld -- \"$1\") || exit 1; case $a in ??????????+*) exit {UNSAFE_DIR};; esac; fi; "
        }
        RemoteOs::Linux | RemoteOs::Other(_) => {
            "a=$(ls -ld -- \"$1\") || exit 1; case $a in ??????????+*) exit {UNSAFE_DIR};; esac; "
        }
    }
    .replace("{UNSAFE_DIR}", &UNSAFE_DIR.to_string());
    // `chk DIR` exits UNSAFE_DIR when someone else could swap entries of DIR:
    // it must be owned by the user or root, carry no write-granting ACL, and
    // be sticky, or else not writable by others nor by a group other than
    // the user's exclusive private group. Every directory up to / is checked
    // (OpenSSH StrictModes style), since swapping a parent redirects the path.
    let check = format!(
        "me=$(id -u) && [ -n \"$me\" ] || exit 1; \
         chk() {{ \
         o=$(find \"$1\" -prune \\( -user 0 -o -user \"$me\" \\)) || exit 1; \
         [ -n \"$o\" ] || exit {UNSAFE_DIR}; \
         {acl}\
         k=$(find \"$1\" -prune -perm -1000) || exit 1; [ -z \"$k\" ] || return 0; \
         w=$(find \"$1\" -prune -perm -0002) || exit 1; [ -z \"$w\" ] || exit {UNSAFE_DIR}; \
         w=$(find \"$1\" -prune -perm -0020) || exit 1; [ -n \"$w\" ] || return 0; \
         g=$({gid} \"$1\") || exit {UNSAFE_DIR}; \
         u=$(id -un) && [ -n \"$u\" ] && [ \"$g\" = \"$(id -g)\" ] && [ \"$(id -gn)\" = \"$u\" ] \
         || exit {UNSAFE_DIR}; \
         e=$(getent group \"$g\") || exit {UNSAFE_DIR}; case $e in *:) ;; *) exit {UNSAFE_DIR};; esac; \
         p=$(getent passwd) && [ -n \"$p\" ] || exit {UNSAFE_DIR}; \
         o=$(printf '%s\\n' \"$p\" | awk -F: -v g=\"$g\" -v u=\"$u\" '$4 == g && $1 != u') \
         || exit {UNSAFE_DIR}; [ -z \"$o\" ] || exit {UNSAFE_DIR}; }}; \
         c={{q}}; while :; do chk \"$c\"; [ \"$c\" = / ] && break; c=${{c%/*}}; \
         [ -n \"$c\" ] || c=/; done; "
    );
    fill_slot(&check, "{q}", start)
}

/// `text` with every `slot` replaced by `bytes`.
fn fill_slot(text: &str, slot: &str, bytes: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(text.len());
    let mut parts = text.split(slot);
    if let Some(first) = parts.next() {
        o.extend_from_slice(first.as_bytes());
    }
    for p in parts {
        o.extend_from_slice(bytes);
        o.extend_from_slice(p.as_bytes());
    }
    o
}

/// Exit codes of [`replace_cmd`]. On [`REPLACE_NOT_OWNER`] the temp file is
/// left in place.
pub const REPLACE_SIZE: i32 = 31;
pub const REPLACE_NOT_OWNER: i32 = 32;
/// The in-place write of a hard-linked file failed and the original content
/// was copied back from the backup.
pub const REPLACE_RESTORED: i32 = 33;
/// The in-place write failed and so did restoring: the backup (path printed,
/// NUL-terminated) and the temp file are kept.
pub const REPLACE_BACKUP_KEPT: i32 = 34;
/// The original's group could not be given to the temp file (not a member
/// of it): nothing is replaced.
pub const REPLACE_GROUP: i32 = 35;
/// The original changed on the remote since it was stamped (see
/// [`stamp_cmd`]): nothing is replaced.
pub const REPLACE_CHANGED: i32 = 36;

/// Shell that sets `s` (the [`stat_stamp`] fields) and `k` (`cksum` of
/// the content) for the file named by `$var`; fails without reading
/// anything unless it is a regular file (a FIFO would block), and when the
/// `stat` fields changed while the checksum ran.
fn stamp_vars(os: &RemoteOs, var: &str) -> String {
    let st = stat_stamp(os, var);
    format!("[ -f \"${var}\" ] && s=$({st}) && k=$(cksum < \"${var}\") && [ \"$({st})\" = \"$s\" ]")
}

/// `stat` of the file named by `$var` printing `inode mtime ctime size mode
/// uid gid` (symlinks followed), times with nanoseconds where `stat` can
/// (else whole seconds). ctime cannot be set back by a user, so a rewrite
/// that restores the mtime still shows; mode and owner changes count too.
fn stat_stamp(os: &RemoteOs, var: &str) -> String {
    let (flag, fine, coarse) = match os {
        RemoteOs::Bsd => ("-f", "%i %Fm %Fc %z %Lp %u %g", "%i %m %c %z %Lp %u %g"),
        RemoteOs::Linux | RemoteOs::Other(_) => {
            ("-c", "%i %.9Y %.9Z %s %a %u %g", "%i %Y %Z %s %a %u %g")
        }
    };
    format!(
        "stat -L {flag} '{fine}' -- \"${var}\" 2>/dev/null || stat -L {flag} '{coarse}' -- \"${var}\""
    )
}

/// Number of fields printed by [`stat_stamp`].
const STAT_STAMP_FIELDS: usize = 7;

/// Prints a fingerprint of the file at `path` (inode, mtime, ctime, size,
/// mode, owner and a content checksum; symlinks followed), to tell later
/// whether it changed.
pub fn stamp_cmd(os: &RemoteOs, path: &[u8]) -> Vec<u8> {
    cat(&[
        b"f=",
        &sh_quote(path),
        format!(
            "; {} || {{ echo 'not a readable regular file' >&2; exit 1; }}; printf '%s %s' \"$s\" \"$k\"",
            stamp_vars(os, "f")
        )
        .as_bytes(),
    ])
}

/// `stat` printing the group id, of `os`.
fn stat_gid_args(os: &RemoteOs) -> &'static str {
    match os {
        RemoteOs::Bsd => "stat -f %g --",
        RemoteOs::Linux | RemoteOs::Other(_) => "stat -c %g --",
    }
}

/// `stat` fields `mode nlink uid gid` of `os`.
fn stat_meta_args(os: &RemoteOs) -> &'static str {
    match os {
        RemoteOs::Bsd => "stat -f '%Lp %l %u %g' --",
        RemoteOs::Linux | RemoteOs::Other(_) => "stat -c '%a %h %u %g' --",
    }
}

/// Put the uploaded temp file `tmp` (`size` bytes) in place of the physical
/// regular file `orig`, keeping its mode:
/// - `orig` must still match `expect` (its [`stamp_cmd`] output when it was
///   downloaded), checked right before writing (after the backup / the
///   temp's group; the temp stays mode 600 until the check passes); else
///   [`REPLACE_CHANGED`] and someone else's newer content is kept;
/// - the temp's size must match, else [`REPLACE_SIZE`];
/// - when the owner is not the current user (and we are not root) nothing is
///   replaced ([`REPLACE_NOT_OWNER`]): ownership cannot be kept;
/// - the original's mode is applied to the temp, then `mv` replaces it
///   atomically (a failed upload never truncates the original);
/// - a file with several hard links keeps its inode: it is first copied to a
///   private backup `.hdir-bak.XXXXXX` next to it (no backup, no write), then
///   the verified temp content is written in place with `cat`. If that write
///   fails the backup is copied back ([`REPLACE_RESTORED`]); if restoring
///   fails too, the backup and the temp stay ([`REPLACE_BACKUP_KEPT`], the
///   backup path printed NUL-terminated).
///
/// An original whose `stat` fields already differ from `expect` is refused
/// first, before any checksum or backup.
///
/// - before the `mv`, the temp gets the original's group (`chgrp`, then the
///   mode again, as `chgrp` may clear setgid); when that is not allowed
///   nothing is replaced ([`REPLACE_GROUP`]) rather than exposing a
///   group-restricted file to another group.
pub fn replace_cmd(os: &RemoteOs, tmp: &[u8], orig: &[u8], size: u64, expect: &[u8]) -> Vec<u8> {
    let (t, o) = (sh_quote(tmp), sh_quote(orig));
    cat(&[
        b"t=",
        &t,
        b"; o=",
        &o,
        format!(
            "\n[ \"$(wc -c < \"$t\" | tr -d ' ')\" = {size} ] || exit {REPLACE_SIZE}\n"
        )
        .as_bytes(),
        format!("m=$({} \"$o\") || exit 1; set -- $m\n", stat_meta_args(os)).as_bytes(),
        format!(
            "if [ \"$3\" != \"$(id -u)\" ]; then [ \"$(id -u)\" = 0 ] && chown \"$3:$4\" \"$t\" || exit {REPLACE_NOT_OWNER}; fi\n"
        )
        .as_bytes(),
        format!("same() {{ {} && [ \"$s $k\" = ", stamp_vars(os, "o")).as_bytes(),
        &sh_quote(expect),
        b" ]; }\n",
        format!(
            "changed() {{ echo 'changed on the remote since it was downloaded' >&2; exit {REPLACE_CHANGED}; }}\n"
        )
        .as_bytes(),
        format!("pre() {{ [ \"$({})\" = ", stat_stamp(os, "o")).as_bytes(),
        &sh_quote(
            &expect
                .split(|&b| b == b' ')
                .take(STAT_STAMP_FIELDS)
                .collect::<Vec<_>>()
                .join(&b' '),
        ),
        b" ]; }\n",
        b"pre || changed\n\
          if [ \"$2\" -gt 1 ]; then\n  \
          b=$(mktemp \"${o%/*}/.hdir-bak.XXXXXX\") || exit 1\n  \
          cp -- \"$o\" \"$b\" || { rm -f -- \"$b\"; exit 1; }\n  \
          same || { rm -f -- \"$b\"; changed; }\n  \
          if cat -- \"$t\" > \"$o\"; then rm -f -- \"$t\" \"$b\"; exit 0; fi\n  \
          echo 'in-place write failed' >&2\n",
        format!(
            "  if cp -- \"$b\" \"$o\"; then rm -f -- \"$b\"; exit {REPLACE_RESTORED}; fi\n  \
             printf '%s\\0' \"$b\"; exit {REPLACE_BACKUP_KEPT}\n"
        )
        .as_bytes(),
        format!(
            "else\n  g=$({} \"$t\") || exit 1\n  \
             if [ \"$g\" != \"$4\" ]; then chgrp \"$4\" \"$t\" || exit {REPLACE_GROUP}; fi\n  \
             same || changed\n  \
             chmod \"$1\" \"$t\" || exit 1\n  \
             mv -- \"$t\" \"$o\"\nfi",
            stat_gid_args(os)
        )
        .as_bytes(),
    ])
}

/// `rm -f` of one file (cleanup of a remote temp file).
pub fn rm_file_cmd(path: &[u8]) -> Vec<u8> {
    cat(&[b"rm -f -- ", &sh_quote(path)])
}

/// An empty file, never over an existing name (a dangling link too): the
/// check, then `set -C` (noclobber) so a name that appears meanwhile fails.
/// Exits [`RENAME_EXISTS`] when the name is taken.
pub fn new_file_cmd(path: &[u8]) -> Vec<u8> {
    let q = sh_quote(path);
    cat(&[
        b"if [ -e ",
        &q,
        b" ] || [ -L ",
        &q,
        format!(" ]; then exit {RENAME_EXISTS}; fi; set -C; : > ").as_bytes(),
        &q,
    ])
}

/// Exit code of [`rm_empty_cmd`] when the file is gone, not a plain file or
/// no longer empty.
pub const NOT_EMPTY: i32 = 18;

/// Undo of [`new_file_cmd`]: remove the file only while it is still an empty
/// plain file. The test and the `rm` are two steps, so a writer on the host
/// that fills or replaces the file in between loses that. Accepted, as for the
/// local undo: the window is a moment and needs another writer.
pub fn rm_empty_cmd(path: &[u8]) -> Vec<u8> {
    let q = sh_quote(path);
    cat(&[
        b"if [ -f ",
        &q,
        b" ] && [ ! -L ",
        &q,
        b" ] && [ ! -s ",
        &q,
        b" ]; then rm -f -- ",
        &q,
        format!("; else exit {NOT_EMPTY}; fi").as_bytes(),
    ])
}

/// `rmdir` (fails unless the directory is empty): undo of a remote mkdir.
pub fn rmdir_cmd(path: &[u8]) -> Vec<u8> {
    cat(&[b"rmdir -- ", &sh_quote(path)])
}

/// How the local `scp` interprets remote paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScpMode {
    /// OpenSSH >= 9.0: SFTP protocol, remote paths are not shell-interpreted.
    Sftp,
    /// Older scp: the remote path goes through the remote shell.
    Legacy,
}

/// Decide the scp mode from the local `ssh -V` output (e.g.
/// `OpenSSH_9.6p1 Ubuntu-...`, `OpenSSH_for_Windows_9.5p2`). Unparsable
/// output is assumed to be a modern (sftp) scp.
pub fn scp_mode_from_version(ssh_v_output: &str) -> ScpMode {
    let major = ssh_v_output.split("OpenSSH_").nth(1).and_then(|r| {
        let r = r.strip_prefix("for_Windows_").unwrap_or(r);
        let digits: String = r.chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().ok()
    });
    match major {
        Some(m) if m < 9 => ScpMode::Legacy,
        _ => ScpMode::Sftp,
    }
}

/// Backslash-escape the glob metacharacters `* ? [ ] \` of an SFTP *source*
/// path. Verified against OpenSSH 10.4 client / 9.6 server: unescaped they
/// expand (`star*` also fetched `starX`), `\\` is needed for a literal
/// backslash, and `{}`, `~`, `%`, `$`, quotes and spaces are literal.
/// Destination paths are not globbed and must stay raw.
pub fn sftp_glob_escape(path: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(path.len());
    for &b in path {
        if matches!(b, b'*' | b'?' | b'[' | b']' | b'\\') {
            o.push(b'\\');
        }
        o.push(b);
    }
    o
}

/// Whether `[user@]host` names a host, and none that ssh or scp could read
/// as an option.
pub fn is_destination(dest: &str) -> bool {
    let host = dest.rsplit_once('@').map_or(dest, |(_, h)| h);
    !dest.starts_with('-') && !host.is_empty() && !host.starts_with('-')
}

fn remote_arg(
    t: &SshTarget,
    path: &[u8],
    mode: ScpMode,
    is_source: bool,
) -> Result<OsString, String> {
    if !is_destination(&t.host) {
        return Err(format!("invalid host: {:?}", t.host));
    }
    let mut b = t.host.as_bytes().to_vec();
    b.push(b':');
    match (mode, is_source) {
        (ScpMode::Legacy, _) => {
            // the old scp hands the path to the login shell: POSIX quoting
            // holds for fish and csh only without these
            if path.iter().any(|c| b"\\!\n".contains(c)) {
                return Err(crate::tr!(
                    "이 scp(OpenSSH 9.0 미만)로는 \\, !, 줄바꿈이 든 원격 경로를 보낼 수 없음",
                    "This scp (OpenSSH < 9.0) cannot pass a remote path holding \\, ! or a newline"
                ));
            }
            b.extend_from_slice(&sh_quote(path))
        }
        (ScpMode::Sftp, true) => b.extend_from_slice(&sftp_glob_escape(path)),
        (ScpMode::Sftp, false) => b.extend_from_slice(path),
    }
    Ok(os_from_bytes(b))
}

/// Local path as an scp argument (kept native, never converted to POSIX).
///
/// scp treats the part before the first `:` as a host, so a relative path whose
/// first component contains `:` gets a `./` (unix) or `.\` (windows) prefix.
/// Windows absolute paths (`C:\Users\x\f.txt`) are passed unchanged: OpenSSH
/// for Windows (Win32-OpenSSH `scp`) recognizes a single-letter drive prefix
/// as a local path, so no rewriting is needed (and `\\?\` forms are avoided
/// because they would confuse the same check).
fn local_arg(p: &Path) -> OsString {
    let os = p.as_os_str();
    if p.is_absolute() {
        return os.to_os_string();
    }
    let b = os_bytes(os);
    let first = b
        .split(|&c| c == b'/' || (cfg!(windows) && c == b'\\'))
        .next()
        .unwrap_or(&b);
    if first.contains(&b':') {
        let mut o = if cfg!(windows) {
            b".\\".to_vec()
        } else {
            b"./".to_vec()
        };
        o.extend_from_slice(&b);
        os_from_bytes(o)
    } else {
        os.to_os_string()
    }
}

/// scp argv copying `src` into directory `dst_dir`.
pub fn scp_argv(
    src: &Endpoint,
    dst_dir: &Endpoint,
    mode: ScpMode,
) -> Result<Vec<OsString>, String> {
    let alone;
    let mut v = vec![os("scp")];
    let (ctrl, port, a, b) = match (src, dst_dir) {
        (Endpoint::Local(_), Endpoint::Local(_)) => {
            return Err("local to local copy is not an scp route (use fs_ops)".into());
        }
        (Endpoint::Local(p), Endpoint::Remote(t, d)) => (
            Some(*t),
            t.port,
            local_arg(p),
            remote_arg(t, d, mode, false)?,
        ),
        (Endpoint::Remote(t, s), Endpoint::Local(p)) => (
            Some(*t),
            t.port,
            remote_arg(t, s, mode, true)?,
            local_arg(p),
        ),
        (Endpoint::Remote(ts, s), Endpoint::Remote(td, d)) => {
            if ts.port != td.port {
                return Err("remote to remote with different ports is unsupported".into());
            }
            v.push(os("-3"));
            // Only share ControlPath when both ends use the same master;
            // else say that none is, or the ssh config could turn it on.
            let ctrl = if ts.control_path == td.control_path {
                *ts
            } else {
                alone = ts.without_sharing();
                &alone
            };
            (
                Some(ctrl),
                ts.port,
                remote_arg(ts, s, mode, true)?,
                remote_arg(td, d, mode, false)?,
            )
        }
    };
    v.push(os("-rp"));
    if let Some(t) = ctrl {
        control_args(t, &mut v);
    }
    // Never prompt (the TUI owns the terminal) and never hang on a dead link.
    v.push(os("-o"));
    v.push(os("BatchMode=yes"));
    net_opts(&mut v);
    port_args(port, "-P", &mut v);
    v.push(os("--"));
    v.push(a);
    v.push(b);
    Ok(v)
}

impl RemoteEntry {
    /// Convert for panel display. Special files are shown as plain files.
    pub fn to_entry(&self) -> Entry {
        let kind = match self.kind {
            RemoteKind::Dir => EntryKind::Dir,
            RemoteKind::Symlink => EntryKind::Symlink {
                target_is_dir: self.target_is_dir,
            },
            RemoteKind::File | RemoteKind::Special => EntryKind::File,
        };
        Entry {
            name: self.name.to_string_lossy().into_owned(),
            os_name: self.name.clone(),
            kind,
            size: self.size,
            modified: self.mtime,
            mode: self.mode,
            hidden: os_bytes(&self.name).first() == Some(&b'.'),
            extra: Default::default(),
        }
    }
}

/// Build remote `chmod` skipping symlinks per item and continuing on per-item
/// errors. Recursive: a mode that lets the owner in (`u+rx`) goes
/// `chmod -R`, which changes a folder before entering it, so a shut folder
/// opens up; any other mode goes `find -depth`, contents before their
/// folder, so it does not shut itself out. A link swapped in by someone
/// with write access while it runs can be followed: anywhere in the tree
/// with `find` (`chmod` gets full paths), for the item itself between the
/// `[ -L ]` check and `chmod -R`. The paths are the panel's absolute ones (a name starting
/// with `-` would read as an option to `find`).
pub fn chmod_cmd(mode: u32, recursive: bool, paths: &[&[u8]]) -> Vec<u8> {
    let mut cmd = b"rc=0; for p in".to_vec();
    for p in paths {
        cmd.push(b' ');
        cmd.extend_from_slice(&sh_quote(p));
    }
    let mode = mode & 0o7777;
    let op = if recursive && mode & 0o500 == 0o500 {
        // a mode that lets the owner in: chmod -R changes each folder
        // before it reads it, so one that was 000 opens up
        format!(
            "; do if [ -L \"$p\" ]; then :; else chmod -R -- {mode:04o} \"$p\" || rc=1; fi; done; exit $rc"
        )
    } else if recursive {
        // contents before their folder (-depth): a mode without x (644)
        // would otherwise shut the folder before its contents are reached;
        // links are skipped, not followed (find's default)
        format!(
            "; do if [ -L \"$p\" ]; then :; else find \"$p\" -depth ! -type l -exec chmod {mode:04o} {{}} + || rc=1; fi; done; exit $rc"
        )
    } else {
        format!(
            "; do if [ -L \"$p\" ]; then :; else chmod -- {mode:04o} \"$p\" || rc=1; fi; done; exit $rc"
        )
    };
    cmd.extend_from_slice(op.as_bytes());
    cmd
}

/// Toggle execute bits on remote non-symlink entries based on mode bits (any x/s/t
/// bit in the 9-char mode field, matching local `mode & 0o111 != 0`), continuing
/// across per-item errors.
pub fn toggle_exec_cmd(paths: &[&[u8]]) -> Vec<u8> {
    let mut cmd = b"rc=0; for p in".to_vec();
    for p in paths {
        cmd.push(b' ');
        cmd.extend_from_slice(&sh_quote(p));
    }
    cmd.extend_from_slice(
        b"; do if [ -L \"$p\" ]; then :; else m=$(ls -ld -- \"$p\" 2>/dev/null | awk '{print substr($1,2,9)}'); case \"$m\" in '') rc=1;; *x*|*s*|*t*) chmod -- a-x \"$p\" || rc=1;; *) chmod -- a+x \"$p\" || rc=1;; esac; fi; done; exit $rc",
    );
    cmd
}

/// Build `chown [-R] -h -- <spec> <paths...>` continuing across per-item errors.
pub fn chown_cmd(spec: &str, recursive: bool, paths: &[&[u8]]) -> Vec<u8> {
    let mut cmd = b"rc=0; for p in".to_vec();
    for p in paths {
        cmd.push(b' ');
        cmd.extend_from_slice(&sh_quote(p));
    }
    let flags = if recursive {
        "chown -R -h -- "
    } else {
        "chown -h -- "
    };
    cmd.extend_from_slice(b"; do ");
    cmd.extend_from_slice(flags.as_bytes());
    cmd.extend_from_slice(&sh_quote(spec.as_bytes()));
    cmd.extend_from_slice(b" \"$p\" || rc=1; done; exit $rc");
    cmd
}

/// Build `ln -s -- <target> <link_path>`, refusing when `<link_path>` already exists
/// (even as a directory or dangling symlink).
pub fn symlink_cmd(target: &[u8], link_path: &[u8]) -> Vec<u8> {
    let q_link = sh_quote(link_path);
    let mut cmd = b"if [ -e ".to_vec();
    cmd.extend_from_slice(&q_link);
    cmd.extend_from_slice(b" ] || [ -L ");
    cmd.extend_from_slice(&q_link);
    cmd.extend_from_slice(b" ]; then echo 'already exists' >&2; exit 1; fi; ln -s -- ");
    cmd.extend_from_slice(&sh_quote(target));
    cmd.push(b' ');
    cmd.extend_from_slice(&q_link);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- follow_cmd

    /// What `sh -c` receives: the script inside `sh -c '<script>'`.
    fn follow_script(path: &[u8]) -> Vec<u8> {
        let cmd = follow_cmd(path);
        let rest = cmd.strip_prefix(b"sh -c ").expect("sh -c ...");
        unquote(rest)
    }

    /// Undo one `sh_quote` (the whole of `q` is one quoted word).
    fn unquote(q: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < q.len() {
            assert_eq!(
                q[i],
                b'\'',
                "a quoted word: {:?}",
                String::from_utf8_lossy(q)
            );
            i += 1;
            while q[i] != b'\'' {
                out.push(q[i]);
                i += 1;
            }
            i += 1;
            if q.get(i) == Some(&b'\\') && q.get(i + 1) == Some(&b'\'') {
                out.push(b'\'');
                i += 2;
            }
        }
        out
    }

    const ODD_PATHS: &[&[u8]] = &[
        b"/var/log/syslog",
        b"/srv/my logs/a b.log",
        b"/srv/it's.log",
        b"/srv/\"double\" $HOME `x` ; rm -rf.log",
        b"/srv/new\nline.log",
        "/srv/한글 로그.log".as_bytes(),
        b"-dash.log",
        b"/srv/\xff\xfe-not-utf8.log",
        b"/srv/'';'\\''",
    ];

    #[test]
    fn follow_cmd_quotes_the_path_inside_the_script_and_the_script_for_sh() {
        for path in ODD_PATHS {
            let script = follow_script(path);
            let quoted = sh_quote(path);
            assert!(
                script.windows(quoted.len()).any(|w| w == quoted.as_slice()),
                "{:?} is in the script quoted once: {}",
                String::from_utf8_lossy(path),
                String::from_utf8_lossy(&script)
            );
            // the whole command is `sh -c` and one quoted word
            let cmd = follow_cmd(path);
            assert!(cmd.starts_with(b"sh -c '"));
            assert!(cmd.ends_with(b"'"));
            assert_eq!(unquote(&cmd[b"sh -c ".len()..]), script);
        }
    }

    #[test]
    fn follow_cmd_has_the_wrapper_that_leaves_nothing_behind() {
        let script = String::from_utf8(follow_script(b"/var/log/x.log")).unwrap();
        for part in [
            "; exec 3<&0; ( exec tail $a -F -- ",
            " ) & p=$!; { while read -r x <&3; do :; done; kill $p; } >/dev/null 2>&1 & ",
            // tail is over: nothing may signal its pid any more
            "wait $p; r=$?; kill $c 2>/dev/null; exit $r",
            "[ -e '/var/log/x.log' ] || echo hdir-follow-missing >&2; LC_ALL=C; export LC_ALL; ",
        ] {
            assert!(script.contains(part), "{part}: {script}");
        }
        // a dash path is only a path after `--`
        assert!(script.contains("-F -- '/var/log/x.log'"), "{script}");
    }

    #[test]
    fn until_stdin_closes_runs_the_program_in_the_background_with_a_stdin_watcher() {
        let s = String::from_utf8(until_stdin_closes(b"tail -F -- 'a b'")).unwrap();
        assert_eq!(
            s,
            "exec 3<&0; ( exec tail -F -- 'a b' ) & p=$!; \
{ while read -r x <&3; do :; done; kill $p; } >/dev/null 2>&1 & \
c=$!; wait $p; r=$?; kill $c 2>/dev/null; exit $r"
        );
    }

    #[test]
    fn a_compound_command_is_refused_and_quoted_separators_are_not() {
        for bad in [
            &b"a; b"[..],
            b"a && b",
            b"a || b",
            b"a | b",
            b"a & b",
            b"if x; then y; fi",
            b"a\nb",
            b"a `b`",
            b"a \"$(b)\"",
            b"(a)",
        ] {
            assert!(
                has_top_level_separator(bad),
                "{}",
                String::from_utf8_lossy(bad)
            );
        }
        for good in [
            &b"tail -F -- 'a;b && c | d'"[..],
            b"\"$D\" logs 'x y'",
            b"tail -- 'it'\\''s; x'",
            b"tail \"a;b\"",
        ] {
            assert!(
                !has_top_level_separator(good),
                "{}",
                String::from_utf8_lossy(good)
            );
        }
    }

    #[test]
    #[should_panic(expected = "one simple command")]
    #[cfg(debug_assertions)]
    fn until_stdin_closes_panics_in_debug_on_a_compound_command() {
        until_stdin_closes(b"cd /x && tail -F y");
    }

    #[test]
    fn follow_cmd_caps_the_first_bytes_by_reading_only_the_end_of_the_file() {
        let script = String::from_utf8(follow_script(b"/var/log/x.log")).unwrap();
        let cap = FOLLOW_FIRST_MAX.to_string();
        // the end of the file only, then its last 200 lines, counted in bytes
        assert!(
            script.contains(&format!(
                "tail -c {cap} -- '/var/log/x.log' 2>/dev/null | tail -n 200 | wc -c"
            )),
            "{script}"
        );
        // followed from that many bytes; the lines are the fallback
        assert!(
            script.contains("exec tail $a -F -- '/var/log/x.log'"),
            "{script}"
        );
        assert!(script.contains("a='-n 200'"), "{script}");
        assert!(script.contains("a=\"-c $n\""), "{script}");
    }

    #[test]
    fn follow_cmd_refuses_what_is_not_a_regular_readable_file_before_tail_starts() {
        let script = String::from_utf8(follow_script(b"/var/log/x.log")).unwrap();
        let tail = script.find("tail -c").unwrap();
        for (test, code) in [("[ -e ", FOLLOW_NOT_FILE), ("[ ! -r ", FOLLOW_NOT_READABLE)] {
            let at = script
                .find(test)
                .unwrap_or_else(|| panic!("{test}: {script}"));
            assert!(at < tail, "{test} is checked before tail: {script}");
            assert!(script.contains(&format!("exit {code}")), "{script}");
        }
        assert!(script.contains("[ ! -f "), "{script}");
        // the sign that it started comes after the checks, before tail
        let ready = script.find(FOLLOW_READY).unwrap();
        assert!(
            script.find("exit 92").unwrap() < ready && ready < tail,
            "{script}"
        );
        assert!(
            script.contains(&format!("echo {FOLLOW_READY} >&2")),
            "{script}"
        );
    }

    #[cfg(unix)]
    mod follow_cmd_run {
        use super::*;
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};

        fn start(path: &std::path::Path) -> std::process::Child {
            let cmd = follow_cmd(path.as_os_str().as_encoded_bytes());
            Command::new("sh")
                .arg("-c")
                .arg(String::from_utf8(cmd).unwrap())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        }

        fn read_exactly(r: &mut impl Read, n: usize) -> String {
            let mut buf = vec![0u8; n];
            r.read_exact(&mut buf).unwrap();
            String::from_utf8(buf).unwrap()
        }

        #[test]
        fn the_script_prints_the_lines_and_closing_stdin_ends_it() {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("my it's 한글.log");
            std::fs::write(&p, "one\ntwo\n").unwrap();
            let mut child = start(&p);
            let mut out = child.stdout.take().unwrap();
            assert_eq!(read_exactly(&mut out, 8), "one\ntwo\n");
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            f.write_all(b"three\n").unwrap();
            assert_eq!(read_exactly(&mut out, 6), "three\n");
            drop(child.stdin.take());
            assert!(
                wait_within(&mut child, 20).is_some(),
                "ends when stdin closes"
            );
            let mut err = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            assert!(err.contains(FOLLOW_READY), "{err}");
        }

        fn shells() -> Vec<&'static str> {
            let mut v = vec!["sh"];
            if std::path::Path::new("/usr/bin/dash").exists()
                || std::path::Path::new("/bin/dash").exists()
            {
                v.push("dash");
            }
            v
        }

        /// A `tail` first on PATH: writes its pid to `pid`, then `body`.
        fn fake_tail(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
            let bin = dir.join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let text = format!(
                // the size probe of the first output also calls `tail`
                "#!/bin/sh\ncase \" $* \" in *\" -F \"*) ;; *) exit 0;; esac\n\
                 echo $$ > '{}'\n{body}\n",
                dir.join("pid").display()
            );
            crate::testutil::write_script(&bin.join("tail"), &text);
            bin
        }

        fn run_with(shell: &str, bin: &std::path::Path, script: &[u8]) -> std::process::Child {
            let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
            Command::new(shell)
                .arg("-c")
                .arg(String::from_utf8(script.to_vec()).unwrap())
                .env("PATH", path)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap()
        }

        /// The exit code, or kill and fail after `secs`.
        fn wait_within(child: &mut std::process::Child, secs: u64) -> Option<i32> {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while std::time::Instant::now() < end {
                if let Some(st) = child.try_wait().unwrap() {
                    return st.code();
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let _ = child.kill();
            panic!("the script did not end");
        }

        fn pid_of(dir: &std::path::Path) -> i32 {
            for _ in 0..1500 {
                if let Ok(t) = std::fs::read_to_string(dir.join("pid"))
                    && let Ok(n) = t.trim().parse()
                {
                    return n;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            panic!("the fake tail did not start");
        }

        fn alive(pid: i32) -> bool {
            Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        }

        fn gone_within(pid: i32, secs: u64) -> bool {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            while std::time::Instant::now() < end {
                if !alive(pid) {
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            false
        }

        #[test]
        fn closing_stdin_kills_a_quiet_tail_and_ends_the_script() {
            for shell in shells() {
                let t = tempfile::tempdir().unwrap();
                let bin = fake_tail(t.path(), "exec sleep 60");
                let log = t.path().join("a.log");
                std::fs::write(&log, "x\n").unwrap();
                let script = until_stdin_closes(b"tail -F -- 'a.log'");
                let mut child = run_with(shell, &bin, &script);
                let pid = pid_of(t.path());
                assert!(alive(pid), "{shell}");
                drop(child.stdin.take());
                // killed by the watcher: SIGTERM
                assert_eq!(wait_within(&mut child, 30), Some(143), "{shell}");
                assert!(gone_within(pid, 10), "{shell}: the tail is gone");

                // the whole follow command, too
                let _ = std::fs::remove_file(t.path().join("pid"));
                let cmd = follow_cmd(log.as_os_str().as_encoded_bytes());
                let mut child = run_with(shell, &bin, &cmd);
                let pid = pid_of(t.path());
                drop(child.stdin.take());
                assert_eq!(wait_within(&mut child, 30), Some(143), "{shell}");
                assert!(gone_within(pid, 10), "{shell}: follow_cmd leaves no tail");
            }
        }

        /// Pids still in process group `pgid`.
        fn group_members(pgid: u32) -> Vec<u32> {
            let out = Command::new("ps")
                .args(["-A", "-o", "pgid=,pid="])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|l| {
                    let mut f = l.split_whitespace().map(|n| n.parse::<u32>().ok());
                    match (f.next()??, f.next()??) {
                        (g, p) if g == pgid => Some(p),
                        _ => None,
                    }
                })
                .collect()
        }

        #[test]
        fn nothing_of_the_script_is_left_when_the_program_ends_by_itself() {
            use std::os::unix::process::CommandExt;
            for shell in shells() {
                let t = tempfile::tempdir().unwrap();
                let bin = fake_tail(t.path(), "exit 7");
                let script = until_stdin_closes(b"tail -F x");
                let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
                let mut child = Command::new(shell)
                    .arg("-c")
                    .arg(String::from_utf8(script).unwrap())
                    .env("PATH", path)
                    .process_group(0)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
                let pgid = child.id();
                assert_eq!(wait_within(&mut child, 30), Some(7), "{shell}");
                // stdin is still open: only the watcher could hold on
                let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
                while !group_members(pgid).is_empty() && std::time::Instant::now() < end {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                assert_eq!(group_members(pgid), Vec::<u32>::new(), "{shell}");
                drop(child.stdin.take());
            }
        }

        #[test]
        fn the_program_is_the_background_job_so_the_kill_reaches_it() {
            // `$p` must be the program: no shell is left in between
            let s = String::from_utf8(until_stdin_closes(b"sleep 60")).unwrap();
            assert!(s.contains("( exec sleep 60 ) & p=$!"), "{s}");
        }

        #[test]
        fn the_status_of_a_program_that_ends_by_itself_comes_back() {
            for shell in shells() {
                let t = tempfile::tempdir().unwrap();
                let bin = fake_tail(t.path(), "exit 7");
                let script = until_stdin_closes(b"tail -F x");
                let mut child = run_with(shell, &bin, &script);
                // stdin stays open: the program's end alone ends the script
                assert_eq!(wait_within(&mut child, 30), Some(7), "{shell}");
                drop(child.stdin.take());
            }
        }

        /// `rm` is a stand-in that takes for ever; the names are those of a
        /// temporary folder.
        #[test]
        fn a_delete_ends_with_its_connection() {
            for shell in shells() {
                let t = tempfile::tempdir().unwrap();
                let dir = t.path().join("한 글 'd'");
                std::fs::create_dir(&dir).unwrap();
                std::fs::write(dir.join("x"), "").unwrap();
                let bin = t.path().join("bin");
                std::fs::create_dir(&bin).unwrap();
                let body = format!(
                    "#!/bin/sh\necho $$ > '{}'\nexec sleep 90\n",
                    t.path().join("pid").display()
                );
                crate::testutil::write_script(&bin.join("rm"), &body);
                use std::os::unix::ffi::OsStrExt;
                let script = delete_cmd(dir.as_os_str().as_bytes(), &[b"x"]);
                let mut child = run_with(shell, &bin, &script);
                let pid = pid_of(t.path());
                drop(child.stdin.take());
                assert_eq!(wait_within(&mut child, 60), Some(143), "{shell}");
                assert!(unsafe { libc::kill(pid, 0) } != 0, "{shell}: it goes on");
                assert!(dir.join("x").exists());
            }
        }

        #[test]
        fn a_missing_file_is_announced_and_followed_when_it_comes() {
            use std::io::BufRead;
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("later.log");
            let mut child = start(&p);
            let mut err = std::io::BufReader::new(child.stderr.take().unwrap()).lines();
            assert_eq!(err.next().unwrap().unwrap(), FOLLOW_READY);
            assert_eq!(err.next().unwrap().unwrap(), FOLLOW_MISSING);
            std::fs::write(&p, "first\n").unwrap();
            assert_eq!(read_exactly(child.stdout.as_mut().unwrap(), 6), "first\n");
            drop(child.stdin.take());
            wait_within(&mut child, 20);
        }

        #[test]
        fn a_huge_file_without_newlines_sends_only_the_last_bytes_and_still_follows() {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("one long line.log");
            let mut body = vec![b'a'; FOLLOW_FIRST_MAX * 4];
            let n = body.len();
            body[n - 3..].copy_from_slice(b"xyz");
            std::fs::write(&p, &body).unwrap();
            let mut child = start(&p);
            let mut out = child.stdout.take().unwrap();
            let first = read_exactly(&mut out, FOLLOW_FIRST_MAX);
            assert!(first.ends_with("aaxyz"), "the end of the file");
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            f.write_all(b"\nnext\n").unwrap();
            // nothing more was sent before this
            assert_eq!(read_exactly(&mut out, 6), "\nnext\n");
            drop(child.stdin.take());
            wait_within(&mut child, 20);
        }

        #[test]
        fn a_normal_file_still_starts_with_its_last_200_lines() {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("it's 한글.log");
            let all: String = (1..=300).map(|i| format!("line {i}\n")).collect();
            std::fs::write(&p, &all).unwrap();
            let want: String = (101..=300).map(|i| format!("line {i}\n")).collect();
            let mut child = start(&p);
            let mut out = child.stdout.take().unwrap();
            assert_eq!(read_exactly(&mut out, want.len()), want);
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            f.write_all(b"more\n").unwrap();
            assert_eq!(read_exactly(&mut out, 5), "more\n");
            drop(child.stdin.take());
            wait_within(&mut child, 20);
        }

        #[test]
        fn an_empty_file_starts_and_a_missing_probe_says_nothing_on_stderr() {
            let t = tempfile::tempdir().unwrap();
            let p = t.path().join("empty.log");
            std::fs::write(&p, "").unwrap();
            let mut child = start(&p);
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            f.write_all(b"hi\n").unwrap();
            assert_eq!(read_exactly(child.stdout.as_mut().unwrap(), 3), "hi\n");
            drop(child.stdin.take());
            wait_within(&mut child, 20);
            let mut err = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            assert_eq!(err.lines().next(), Some(FOLLOW_READY), "{err}");
            assert!(!err.contains("tail:"), "{err}");
        }

        #[test]
        fn a_folder_is_refused_with_its_own_code_and_an_unreadable_file_too() {
            let t = tempfile::tempdir().unwrap();
            let mut child = start(t.path());
            assert_eq!(wait_within(&mut child, 20), Some(FOLLOW_NOT_FILE));
            let mut err = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            assert!(!err.contains(FOLLOW_READY), "refused before it started");

            let p = t.path().join("secret.log");
            std::fs::write(&p, "x\n").unwrap();
            let none = std::os::unix::fs::PermissionsExt::from_mode(0o000);
            std::fs::set_permissions(&p, none).unwrap();
            // root reads everything: there it would be followed
            if std::fs::File::open(&p).is_err() {
                let code = wait_within(&mut start(&p), 20);
                assert_eq!(code, Some(FOLLOW_NOT_READABLE));
            }
        }
    }

    fn t(port: Option<u16>) -> SshTarget {
        SshTarget {
            host: "prod".into(),
            port,
            control_path: PathBuf::from("/c/cm-1"),
        }
    }
    fn v(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }
    fn s(b: Vec<u8>) -> String {
        String::from_utf8(b).unwrap()
    }

    #[test]
    fn uname_variants() {
        assert_eq!(parse_uname("Linux\n"), RemoteOs::Linux);
        assert_eq!(parse_uname("Darwin\n"), RemoteOs::Bsd);
        assert_eq!(parse_uname("FreeBSD"), RemoteOs::Bsd);
        assert_eq!(parse_uname("  OpenBSD \n"), RemoteOs::Bsd);
        assert_eq!(parse_uname("SunOS\n"), RemoteOs::Other("SunOS".into()));
        assert_eq!(parse_uname(""), RemoteOs::Other(String::new()));
        assert_eq!(parse_uname("Linux\nextra"), RemoteOs::Linux);
    }

    #[test]
    fn quoting() {
        assert_eq!(sh_quote(b"abc"), b"'abc'");
        assert_eq!(sh_quote(b""), b"''");
        assert_eq!(sh_quote(b"it's"), b"'it'\\''s'");
        assert_eq!(sh_quote(b"a\nb"), b"'a\nb'");
        assert_eq!(sh_quote(b"\xff\xfe x"), b"'\xff\xfe x'");
        assert_eq!(sh_quote(b"'"), b"''\\'''");
    }

    #[test]
    fn a_target_without_sharing_turns_it_off_on_every_argv() {
        let shared = t(None);
        let alone = shared.without_sharing();
        assert!(!uses_master(&alone));
        for argv in [
            master_argv(&alone),
            check_argv(&alone),
            exec_argv(&alone, b"ls"),
            remote_shell_argv(&alone, b"/a b", "ls"),
        ] {
            let at = argv.iter().position(|a| a == "ControlPath=none");
            assert!(at.is_some_and(|i| argv[i - 1] == "-o"), "{argv:?}");
            assert!(!argv.iter().any(|a| a == "-fN"), "{argv:?}");
        }
    }

    #[test]
    fn a_copy_between_servers_shares_only_when_both_ends_use_one_master() {
        let shared = t(None);
        let alone = shared.without_sharing();
        let path = |a: &SshTarget, b: &SshTarget| {
            let argv = scp_argv(
                &Endpoint::Remote(a, b"/s"),
                &Endpoint::Remote(b, b"/d"),
                ScpMode::Sftp,
            )
            .unwrap();
            let paths: Vec<String> = argv
                .iter()
                .filter_map(|x| x.to_str()?.strip_prefix("ControlPath="))
                .map(str::to_string)
                .collect();
            paths
        };
        assert_eq!(path(&shared, &alone), ["none"]);
        assert_eq!(path(&alone, &shared), ["none"]);
        assert_eq!(path(&alone, &alone), ["none"]);
        assert_eq!(path(&shared, &shared), ["/c/cm-1"]);
    }

    #[test]
    fn ssh_argvs() {
        assert_eq!(
            master_argv(&t(None)),
            v(&[
                "ssh",
                "-o",
                "ControlMaster=yes",
                "-o",
                "ControlPersist=10m",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "-fN",
                "--",
                "prod"
            ])
        );
        assert_eq!(
            master_argv(&t(Some(2222))),
            v(&[
                "ssh",
                "-o",
                "ControlMaster=yes",
                "-o",
                "ControlPersist=10m",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "-p",
                "2222",
                "-fN",
                "--",
                "prod"
            ])
        );
        assert_eq!(
            check_argv(&t(Some(22))),
            v(&[
                "ssh",
                "-O",
                "check",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "-p",
                "22",
                "--",
                "prod"
            ])
        );
        assert_eq!(
            unwrapped(exec_argv(&t(None), b"ls 'a b'")),
            v(&[
                "ssh",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "--",
                "prod",
                "ls 'a b'"
            ])
        );
        let a = exec_argv(&t(Some(2200)), b"x");
        assert_eq!(a[11], OsString::from("-p"));
        assert_eq!(a[12], OsString::from("2200"));
        assert_eq!(unwrapped(a).last().unwrap(), &OsString::from("x"));
    }

    /// The argv with its remote command as it was before [`login_safe`].
    fn unwrapped(v: Vec<OsString>) -> Vec<OsString> {
        v.into_iter()
            .map(|a| {
                // the wrapper is ASCII (its `\` must stay one, on Windows too)
                let b = a.to_string_lossy().into_owned();
                login_unwrap(b.as_bytes()).map_or(a, os_from_bytes)
            })
            .collect()
    }

    #[test]
    fn sftp_argv_is_exec_argv_asking_for_the_subsystem() {
        for target in [t(None), t(Some(2200))] {
            let mut want = exec_argv(&target, b"x");
            want.truncate(want.len() - 3);
            let at = want.iter().position(|a| a == "BatchMode=yes").unwrap() - 1;
            want.splice(at..at, ["-o", "ControlMaster=no"].map(OsString::from));
            want.extend(["-s", "--", "prod", "sftp"].map(OsString::from));
            assert_eq!(sftp_argv(&target), want);
        }
    }

    #[test]
    fn windows_argv_is_sftp_argv_with_a_command_in_place_of_the_subsystem() {
        for target in [t(None), t(Some(2200))] {
            let mut want = sftp_argv(&target);
            want.truncate(want.len() - 4);
            want.extend(["--", "prod", "powershell -x"].map(OsString::from));
            assert_eq!(windows_argv(&target, "powershell -x"), want);
        }
    }

    #[test]
    fn exec_argv_sends_the_command_in_login_safe_ascii_even_with_raw_bytes() {
        let a = exec_argv(&t(None), b"cat '\xff'");
        // stdin reaches the command (a crontab is sent that way)
        assert!(!a.iter().any(|w| w == "-n" || w == "-f"), "{a:?}");
        let last = a
            .last()
            .unwrap()
            .to_str()
            .expect("plain ASCII, on Windows too");
        assert_eq!(login_unwrap(last.as_bytes()).unwrap(), b"cat '\xff'");
    }

    /// Every byte but NUL, in the awkward places.
    fn nasty() -> Vec<Vec<u8>> {
        let all: Vec<u8> = (1..=255u8).filter(|&b| b != b'\'').collect();
        vec![
            br#"printf '%s\n' "it's" '\' "!x" '$HOME' '%d' "\\'""#.to_vec(),
            b"echo a; echo 'b\nc'; f() { echo \"$1\"; }; f '\xed\x95\x9c'".to_vec(),
            br#"x='\'\'''; echo "$x" `echo !!` $(echo '!$')"#.to_vec(),
            [b"printf '%s' '".as_slice(), &all, b"'"].concat(),
        ]
    }

    #[test]
    fn login_safe_round_trips_and_holds_only_what_every_shell_reads_plainly() {
        for s in nasty() {
            let w = login_safe(&s);
            assert_eq!(login_unwrap(&w).as_deref(), Some(s.as_slice()));
            let body = &w[LOGIN_SAFE_HEAD.len()..w.len() - LOGIN_SAFE_TAIL.len()];
            // one single-quoted word: no quote ends it early
            assert!(!body.contains(&b'\''));
            // csh: no history `!`, no newline; plain printable ASCII only
            assert!(
                body.iter()
                    .all(|&b| (b' '..=b'~').contains(&b) && b != b'!')
            );
            // fish: a backslash is never followed by `'` or `\`, only by an
            // octal digit (kept as it is inside single quotes)
            for (i, _) in body.iter().enumerate().filter(|(_, b)| **b == b'\\') {
                assert!(
                    body[i + 1].is_ascii_digit(),
                    "{}",
                    String::from_utf8_lossy(body)
                );
            }
            // inside sh's double quotes, nothing expands
            assert!(!body.iter().any(|b| b"$`\"".contains(b)));
        }
    }

    /// Run `cmd` as `shell -c CMD`, as `ssh` does with a login shell;
    /// `None` when the shell is not installed.
    #[cfg(unix)]
    fn through(shell: &str, cmd: &[u8]) -> Option<(Vec<u8>, Option<i32>)> {
        use std::os::unix::ffi::OsStrExt;
        let out = std::process::Command::new(shell)
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(cmd))
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        Some((out.stdout, out.status.code()))
    }

    #[cfg(unix)]
    #[test]
    fn every_installed_login_shell_runs_the_script_as_sh_would() {
        let mut ran = Vec::new();
        for s in nasty() {
            let want = through("sh", &s).unwrap();
            for shell in [
                "sh", "bash", "dash", "zsh", "ksh", "mksh", "fish", "csh", "tcsh",
            ] {
                let Some(got) = through(shell, &login_safe(&s)) else {
                    continue;
                };
                assert_eq!(got, want, "{shell}: {}", String::from_utf8_lossy(&s));
                ran.push(shell);
            }
        }
        assert!(ran.contains(&"sh"));
        eprintln!("login shells tried: {ran:?}");
        let (_, code) = through("sh", &login_safe(b"exit 7")).unwrap();
        assert_eq!(code, Some(7));
    }

    #[cfg(unix)]
    #[test]
    fn every_installed_login_shell_runs_the_crontab_install_script() {
        use std::io::{Seek, Write};
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("crontab");
        crate::testutil::write_script(
            &fake,
            "#!/bin/sh\ncase $1 in -l) cat \"$FAKE_TAB\" ;; *) cat \"$1\" > \"$FAKE_TAB\" ;; esac\n",
        );
        // run nothing unless the fake is what is found: never the real one
        let guard = [
            b"[ \"$(command -v crontab)\" = ".as_slice(),
            &sh_quote(fake.as_os_str().as_bytes()),
            b" ] || exit 99; ",
        ]
        .concat();
        let script = [guard, crate::cron_sys::install_script(2, 3, false)].concat();
        let wrapped = login_safe(&script);
        let path = format!("{}:/usr/bin:/bin", dir.path().display());
        let mut ran = Vec::new();
        for shell in [
            "sh", "bash", "dash", "zsh", "ksh", "mksh", "fish", "csh", "tcsh",
        ] {
            let tab = dir.path().join(format!("tab-{shell}"));
            std::fs::write(&tab, "a\n").unwrap();
            let mut stdin = tempfile::tempfile().unwrap();
            stdin.write_all(b"a\nbc\n").unwrap();
            stdin.rewind().unwrap();
            // no rc files of this account: HOME is the empty test folder
            // found on this PATH, run with the script's
            let found = std::env::var_os("PATH").and_then(|p| {
                std::env::split_paths(&p)
                    .map(|d| d.join(shell))
                    .find(|f| f.is_file())
            });
            let Some(program) = found else {
                continue;
            };
            let Ok(out) = std::process::Command::new(program)
                .arg("-c")
                .arg(std::ffi::OsStr::from_bytes(&wrapped))
                .env_clear()
                .env("PATH", &path)
                .env("HOME", dir.path())
                .env("TMPDIR", dir.path())
                .env("FAKE_TAB", &tab)
                .stdin(stdin)
                .output()
            else {
                continue;
            };
            assert_eq!(out.status.code(), Some(0), "{shell}: {out:?}");
            assert_eq!(std::fs::read(&tab).unwrap(), b"bc\n", "{shell}");
            ran.push(shell);
        }
        assert!(ran.contains(&"sh"));
        eprintln!("login shells tried: {ran:?}");
    }

    #[test]
    fn batches_keep_every_item_in_order_within_the_budget() {
        let names: Vec<Vec<u8>> = (0..5000)
            .map(|i| format!("{}'{i}", "한".repeat(20)).into_bytes())
            .collect();
        let refs: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
        let runs = batches(&refs, rm_cmd);
        assert!(runs.len() > 1);
        for r in &runs {
            assert!(login_safe(&rm_cmd(r)).len() <= WRAPPED_BUDGET);
            assert_eq!(login_safe_len(&rm_cmd(r)), login_safe(&rm_cmd(r)).len());
        }
        let back: Vec<&[u8]> = runs.into_iter().flatten().collect();
        assert_eq!(back, refs);
        // an item too long for any command goes alone
        let big = vec![b'\''; WRAPPED_BUDGET];
        let runs = batches(&[b"a", &big, b"b"], rm_cmd);
        assert_eq!(runs.len(), 3);
        assert!(batches(&[], rm_cmd).is_empty());
    }

    #[test]
    fn a_script_holding_a_nul_runs_nothing() {
        let w = login_safe(b"rm -rf -- '/x\0/../..'");
        assert!(!w.windows(2).any(|p| p == b"rm"));
        assert!(login_unwrap(&w).is_none());
        #[cfg(unix)]
        {
            let (out, code) = through("sh", &w).unwrap();
            assert!(out.is_empty());
            assert_eq!(code, Some(125));
        }
    }

    #[test]
    fn legacy_scp_refuses_a_path_the_login_shell_could_misread() {
        let tg = t(None);
        let here = Endpoint::Local(Path::new("/tmp"));
        for bad in [&b"/a\\b"[..], b"/a!b", b"/a\nb"] {
            let src = Endpoint::Remote(&tg, bad);
            assert!(scp_argv(&src, &here, ScpMode::Legacy).is_err());
            assert!(scp_argv(&src, &here, ScpMode::Sftp).is_ok());
        }
        let src = Endpoint::Remote(&tg, b"/it's a b");
        assert!(scp_argv(&src, &here, ScpMode::Legacy).is_ok());
    }

    #[test]
    fn list_cmd_linux() {
        let c = s(list_cmd(&RemoteOs::Linux, b"/srv/a b", true));
        assert_eq!(
            c,
            "cd -- '/srv/a b' && find . -mindepth 1 -maxdepth 1 -printf '%y\\t%s\\t%T@\\t%m\\t%Y\\t%P\\0'"
        );
        let c = s(list_cmd(&RemoteOs::Linux, b"/x'y\nz", false));
        assert!(c.starts_with("cd -- '/x'\\''y\nz' && find ."));
        assert!(c.contains("! -name '.*'"));
        assert_eq!(
            list_cmd(&RemoteOs::Other("SunOS".into()), b"/", true),
            list_cmd(&RemoteOs::Linux, b"/", true)
        );
    }

    #[test]
    fn list_cmd_bsd() {
        let c = s(list_cmd(&RemoteOs::Bsd, b"/Users/a b", true));
        assert!(c.starts_with("cd -- '/Users/a b' && n= && for f in * .[!.]* ..?*; do "));
        assert!(c.contains("[ -e \"$f\" ] || [ -L \"$f\" ] || continue; n=1;"));
        assert!(c.contains("t=$(stat -L -f %HT -- \"./$f\" 2>/dev/null) || t=;"));
        assert!(c.contains("stat -n -f '%HT%t%z%t%m%t%Lp%t' -- \"./$f\""));
        assert!(c.contains("printf '%s\\t%s\\0' \"$t\" \"$f\""));
        assert!(c.ends_with("done && { [ -n \"$n\" ] || LC_ALL=C ls -f . >/dev/null; }"));
        let c = s(list_cmd(&RemoteOs::Bsd, b"/it's", false));
        assert!(c.contains("'/it'\\''s'"));
        assert!(c.contains("for f in *; do"));
        assert!(!c.contains(".[!.]*"));
    }

    #[test]
    fn parse_linux_sample() {
        let mut out = Vec::new();
        out.extend_from_slice(b"d\t4096\t1700000000.5000000000\t755\td\tsub dir\0");
        out.extend_from_slice(
            b"f\t12\t1700000001.0000000000\t644\tf\t\xed\x95\x9c\xea\xb8\x80.txt\0",
        );
        out.extend_from_slice(b"l\t5\t1700000002.25\t777\td\tlink\0");
        out.extend_from_slice(b"p\t0\t1700000003.0\t600\tp\tfifo\0");
        out.extend_from_slice(b"s\t0\t1700000003.0\t600\ts\tsock\0");
        out.extend_from_slice(b"c\t0\t1700000003.0\t600\tc\tchr\0");
        out.extend_from_slice(b"f\t1\t1700000004.0\t644\tf\ttab\tin\nname\0");
        out.extend_from_slice(b"f\t1\t1700000004.0\t644\tf\tbad\xff\xfename\0");
        let (e, bad) = parse_listing(&RemoteOs::Linux, &out);
        assert_eq!(bad, 0);
        assert_eq!(e.len(), 8);
        assert_eq!(e[0].name, OsString::from("sub dir"));
        assert_eq!(e[0].kind, RemoteKind::Dir);
        assert_eq!(e[0].size, 4096);
        assert_eq!(e[0].mode, 0o755);
        assert_eq!(
            e[0].mtime,
            Some(UNIX_EPOCH + Duration::new(1_700_000_000, 500_000_000))
        );
        assert_eq!(e[1].name, OsString::from("한글.txt"));
        assert_eq!(e[1].kind, RemoteKind::File);
        assert_eq!(e[2].kind, RemoteKind::Symlink);
        assert!(e[2].target_is_dir);
        assert!(!e[1].target_is_dir);
        assert_eq!(
            e[2].mtime,
            Some(UNIX_EPOCH + Duration::new(1_700_000_002, 250_000_000))
        );
        assert_eq!(e[3].kind, RemoteKind::Special);
        assert_eq!(e[4].kind, RemoteKind::Special);
        assert_eq!(e[5].kind, RemoteKind::Special);
        assert_eq!(&*os_bytes(&e[6].name), b"tab\tin\nname");
        #[cfg(unix)]
        assert_eq!(&*os_bytes(&e[7].name), b"bad\xff\xfename");
        #[cfg(windows)]
        assert_eq!(e[7].name, OsString::from("bad\u{fffd}\u{fffd}name"));
    }

    #[test]
    fn parse_bsd_sample() {
        let out = b"Directory\t96\t1700000000\t755\tDirectory\td\0Regular File\t3\t1700000001\t644\tRegular File\tf f\0\
Symbolic Link\t4\t1700000002\t755\tDirectory\tl\0Fifo File\t0\t1700000003\t644\tFifo File\tq\0Socket\t0\t1\t644\tSocket\ts\0\
Character Device\t0\t1\t600\tCharacter Device\tc\0Block Device\t0\t1\t600\tBlock Device\tb\0\
Symbolic Link\t4\t1\t755\t\tbroken\0Symbolic Link\t4\t1\t755\tRegular File\tlf\0";
        let (e, bad) = parse_listing(&RemoteOs::Bsd, out);
        assert_eq!(bad, 0);
        let k: Vec<_> = e.iter().map(|x| x.kind).collect();
        use RemoteKind::*;
        assert_eq!(
            k,
            vec![
                Dir, File, Symlink, Special, Special, Special, Special, Symlink, Symlink
            ]
        );
        assert!(e[2].target_is_dir);
        assert!(!e[7].target_is_dir, "broken link: target unknown");
        assert!(!e[8].target_is_dir);
        assert_eq!(e[1].name, OsString::from("f f"));
        assert_eq!(
            e[0].mtime,
            Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        assert_eq!(e[0].mode, 0o755);
    }

    #[test]
    fn a_remote_entry_without_a_time_matches_no_time_rule_but_a_size_rule() {
        let (e, bad) = parse_listing(
            &RemoteOs::Linux,
            b"f\t5\t\t644\tf\tno time\0f\t5\t9.5\t644\tf\ttimed\0",
        );
        assert_eq!(bad, 0);
        assert_eq!(
            e[0].mtime, None,
            "an unreadable time is unknown, not the epoch"
        );
        let entry = e[0].to_entry();
        let now = SystemTime::now();
        let hit = |t: &str| {
            crate::pattern::Rule::parse(t)
                .unwrap()
                .selects(&crate::panel::subject(&entry), now)
        };
        assert!(!hit("newer:1d") && !hit("older:1d"));
        assert!(hit(">1") && hit("=5"), "the size is a real listing value");
        let timed = e[1].to_entry();
        let old = crate::pattern::Rule::parse("older:1d").unwrap();
        assert!(old.selects(&crate::panel::subject(&timed), now));
    }

    #[test]
    fn parse_malformed_counted() {
        let out =
            b"f\t1\t1.0\t644\tf\tok\0garbage\0f\tNaN\t1.0\t644\tf\tx\0f\t1\t1.0\t999\tf\tbadmode\0\
f\t1\t1.0\t644\tf\t\0zz\t1\t1.0\t644\tf\tn\0\0f\t2\t2.0\t600\tf\tok2\0f\t1\t1.0\t644\told-layout\0";
        let (e, bad) = parse_listing(&RemoteOs::Linux, out);
        assert_eq!(e.len(), 2);
        assert_eq!(bad, 7);
        assert_eq!(e[1].name, OsString::from("ok2"));
        let (e, bad) = parse_listing(&RemoteOs::Bsd, b"Weird\t1\t1\t644\t\tn\0");
        assert!(e.is_empty());
        assert_eq!(bad, 1);
        assert_eq!(parse_listing(&RemoteOs::Linux, b""), (vec![], 0));
    }

    /// Fixture for the real-shell listing tests.
    #[cfg(unix)]
    fn list_fixture(d: &Path) {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::fs::symlink;
        std::fs::write(d.join("plain"), "abc").unwrap();
        // independent of the umask
        std::fs::set_permissions(d.join("plain"), std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(d.join(".hid"), "").unwrap();
        std::fs::write(d.join("한글\t탭\n개행 'q'"), "xy").unwrap();
        std::fs::create_dir(d.join("sub dir")).unwrap();
        symlink("sub dir", d.join("lnd")).unwrap();
        symlink("plain", d.join("lnf")).unwrap();
        symlink("nope", d.join("bad")).unwrap();
    }

    #[cfg(unix)]
    fn run_list(os: &RemoteOs, show_hidden: bool) -> (Vec<RemoteEntry>, usize, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        list_fixture(d.path());
        let cmd = list_cmd(os, os_bytes(d.path().as_os_str()).as_ref(), show_hidden);
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(os_from_bytes(cmd))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let (e, bad) = parse_listing(os, &out.stdout);
        (e, bad, d)
    }

    #[cfg(unix)]
    fn check_real_listing(os: &RemoteOs) {
        let (mut e, bad, _d) = run_list(os, true);
        assert_eq!(bad, 0);
        assert_eq!(e.len(), 7);
        e.sort_by(|a, b| a.name.cmp(&b.name));
        let get = |n: &str| e.iter().find(|x| x.name == n).unwrap();
        let p = get("plain");
        assert_eq!((p.kind, p.size, p.mode), (RemoteKind::File, 3, 0o644));
        assert!(p.mtime.is_some());
        let k = get("한글\t탭\n개행 'q'");
        assert_eq!((k.kind, k.size), (RemoteKind::File, 2));
        assert_eq!(get(".hid").size, 0);
        let sd = get("sub dir");
        assert_eq!(sd.kind, RemoteKind::Dir);
        assert!(!sd.target_is_dir);
        let ld = get("lnd");
        assert_eq!(ld.kind, RemoteKind::Symlink);
        assert!(ld.target_is_dir, "symlink to dir");
        let lf = get("lnf");
        assert_eq!(lf.kind, RemoteKind::Symlink);
        assert!(!lf.target_is_dir, "symlink to file");
        let b = get("bad");
        assert_eq!(b.kind, RemoteKind::Symlink);
        assert!(!b.target_is_dir, "dangling symlink");
        let (visible, bad, _d) = run_list(os, false);
        assert_eq!(bad, 0);
        assert_eq!(visible.len(), 6);
        assert!(visible.iter().all(|x| x.name != ".hid"));
    }

    /// A Mac lets a login by ssh into `Documents`, but not read it: the shell
    /// finds no names then and calls that a success.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_may_be_entered_but_not_read_is_no_empty_one() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let mode = |m| std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(m));
        let list = |hidden| {
            let cmd = list_cmd(&RemoteOs::Bsd, &os_bytes(d.path().as_os_str()), hidden);
            let mut sh = std::process::Command::new("/bin/sh");
            sh.arg("-c").arg(os_from_bytes(cmd)).output()
        };
        for hidden in [false, true] {
            let out = list(hidden).unwrap();
            assert!(out.status.success(), "an empty one: {out:?}");
            assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
        }
        // one that shows nothing but has a hidden entry
        std::fs::write(d.path().join(".a"), "").unwrap();
        let out = list(false).unwrap();
        assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
        mode(0o311).unwrap();
        let refused = std::fs::read_dir(d.path()).is_err();
        let got = [list(false), list(true)];
        mode(0o755).unwrap();
        if !refused {
            eprintln!("not tested: root reads every folder");
            return;
        }
        for out in got.map(Result::unwrap) {
            assert!(!out.status.success() && out.stdout.is_empty(), "{out:?}");
            let said = String::from_utf8_lossy(&out.stderr);
            assert!(said.contains("ermission"), "{said}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bsd_list_cmd_real_stat() {
        check_real_listing(&RemoteOs::Bsd);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_list_cmd_real_find() {
        check_real_listing(&RemoteOs::Linux);
    }

    #[test]
    fn remote_rows_show_perm_from_the_listing_and_blank_owner_and_link() {
        use crate::classic::{Column, Columns, row_cols};
        let r = RemoteEntry {
            name: OsString::from("링크 \"x\".txt"),
            kind: RemoteKind::Symlink,
            size: 7,
            mtime: None,
            mode: 0o755,
            target_is_dir: false,
        };
        let e = r.to_entry();
        assert_eq!(e.extra, crate::panel::Extra::default());
        let cols = Columns::new(vec![
            Column::Name,
            Column::Perm,
            Column::Owner,
            Column::Link,
        ]);
        let row = row_cols(&e, 60, false, &cols, |_| None);
        assert!(row.contains("rwxr-xr-x"), "{row:?}");
        assert!(
            row[row.find("rwxr-xr-x").unwrap() + 9..].trim().is_empty(),
            "{row:?}"
        );
    }

    #[test]
    fn to_entry_conversion() {
        let r = RemoteEntry {
            name: OsString::from("한글"),
            kind: RemoteKind::Symlink,
            size: 7,
            mtime: None,
            mode: 0o777,
            target_is_dir: true,
        };
        let e = r.to_entry();
        assert_eq!(e.name, "한글");
        assert_eq!(e.os_name, OsString::from("한글"));
        assert_eq!(
            e.kind,
            EntryKind::Symlink {
                target_is_dir: true
            }
        );
        assert_eq!(e.size, 7);
        assert!(!e.hidden);
        let mut r2 = r.clone();
        r2.kind = RemoteKind::Special;
        r2.name = OsString::from(".x");
        let e = r2.to_entry();
        assert_eq!(e.kind, EntryKind::File);
        assert!(e.hidden);
        r2.kind = RemoteKind::Dir;
        assert_eq!(r2.to_entry().kind, EntryKind::Dir);
    }

    #[test]
    fn simple_cmds() {
        assert_eq!(s(head_cmd(b"/a b", 65536)), "head -c 65536 -- '/a b'");
        assert_eq!(s(mkdir_cmd(b"/a'b")), "mkdir -- '/a'\\''b'");
        assert_eq!(s(mv_cmd(b"a", b"b c", false)), "mv -- 'a' 'b c'");
        assert_eq!(s(mv_cmd(b"a", b"b", true)), "mv -n -- 'a' 'b'");
        assert_eq!(s(rm_cmd(&[b"a", b"b\nc"])), "rm -rf -- 'a' 'b\nc'");
    }

    #[test]
    fn rename_cmd_checks_the_target_in_the_same_command() {
        assert_eq!(
            s(rename_cmd(b"/d/a b", b"/d/it's")),
            "if [ -e '/d/it'\\''s' ] || [ -L '/d/it'\\''s' ]; then exit 17; fi; \
             mv -n -- '/d/a b' '/d/it'\\''s' || exit $?; \
             if [ -e '/d/a b' ] || [ -L '/d/a b' ]; then exit 17; fi"
        );
        // leading dash and newline stay inside the quotes
        let c = s(rename_cmd(b"/d/-a", b"/d/b\nc"));
        assert!(c.contains("mv -n -- '/d/-a' '/d/b\nc' || exit $?; "), "{c}");
        assert_eq!(RENAME_EXISTS, 17);
    }

    #[test]
    fn new_file_commands_quote_and_check_first() {
        assert_eq!(
            s(new_file_cmd(b"/d/it's")),
            "if [ -e '/d/it'\\''s' ] || [ -L '/d/it'\\''s' ]; then exit 17; fi; \
             set -C; : > '/d/it'\\''s'"
        );
        assert_eq!(
            s(rm_empty_cmd(b"/d/-a b")),
            "if [ -f '/d/-a b' ] && [ ! -L '/d/-a b' ] && [ ! -s '/d/-a b' ]; \
             then rm -f -- '/d/-a b'; else exit 18; fi"
        );
    }

    #[cfg(unix)]
    #[test]
    fn new_file_commands_run_by_a_real_sh() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let run = |c: Vec<u8>| {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(std::ffi::OsStr::from_bytes(&c))
                .output()
                .unwrap()
                .status
                .code()
        };
        let p = t.path().join("한글 'q' $(x)\n-y");
        let b = p.as_os_str().as_bytes();
        assert_eq!(run(new_file_cmd(b)), Some(0));
        assert_eq!(std::fs::read(&p).unwrap(), b"");
        assert_eq!(run(new_file_cmd(b)), Some(RENAME_EXISTS));
        std::fs::write(&p, "kept").unwrap();
        assert_eq!(run(rm_empty_cmd(b)), Some(NOT_EMPTY));
        assert_eq!(std::fs::read(&p).unwrap(), b"kept");
        std::fs::write(&p, "").unwrap();
        assert_eq!(run(rm_empty_cmd(b)), Some(0));
        assert!(!p.exists());
        assert_eq!(run(rm_empty_cmd(b)), Some(NOT_EMPTY), "gone already");
        // links: a dangling one is a taken name, and a link to an empty
        // file is not removed (nor what it points to)
        let target = t.path().join("target");
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let lb = link.as_os_str().as_bytes();
        assert_eq!(run(new_file_cmd(lb)), Some(RENAME_EXISTS));
        assert!(!target.exists(), "the link was not followed");
        std::fs::write(&target, "").unwrap();
        assert_eq!(run(rm_empty_cmd(lb)), Some(NOT_EMPTY));
        assert!(link.symlink_metadata().is_ok() && target.exists());
        // the parent `/` joins without a double slash
        assert_eq!(
            s(new_file_cmd(
                std::path::Path::new("/").join("x").as_os_str().as_bytes()
            )),
            "if [ -e '/x' ] || [ -L '/x' ]; then exit 17; fi; set -C; : > '/x'"
        );
        // a folder that cannot be written to is an error, not a success
        let gone = t.path().join("no/such");
        assert!(run(new_file_cmd(gone.as_os_str().as_bytes())) != Some(0));
    }

    #[test]
    fn preview_cmd_classifies_then_prints_size_and_head() {
        assert_eq!(
            s(preview_cmd(&RemoteOs::Linux, b"/d/it's -x", 65539)),
            "if [ -d '/d/it'\\''s -x' ]; then cd -- '/d/it'\\''s -x' || exit 1; \
             [ -r . ] || { echo 'permission denied' >&2; exit 1; }; \
             { s=$( { { find . ! -name . -prune -print0; echo $? >&3; } \
             | LC_ALL=C tr -dc '\\000' | head -c 10001 | wc -c >&4; } 3>&1 ); } 4>&1; \
             case $s in 0|141|269) exit 20;; esac; echo 'cannot list the directory' >&2; exit 1; \
             elif [ -f '/d/it'\\''s -x' ]; then n=$(stat -L -c %s -- '/d/it'\\''s -x') || exit 1; \
             printf '%s\\n' $n; head -c 65539 -- '/d/it'\\''s -x'; \
             elif [ -e '/d/it'\\''s -x' ]; then exit 21; \
             elif [ -L '/d/it'\\''s -x' ]; then exit 23; \
             else exit 22; fi"
        );
        assert_eq!(
            (
                PREVIEW_DIR,
                PREVIEW_SPECIAL,
                PREVIEW_MISSING,
                PREVIEW_BROKEN
            ),
            (20, 21, 22, 23)
        );
        assert_eq!(REMOTE_DIR_CAP, 10_000);
    }

    #[test]
    fn preview_size_comes_from_stat_per_os_never_wc() {
        let l = s(preview_cmd(&RemoteOs::Linux, b"/a", 10));
        let b = s(preview_cmd(&RemoteOs::Bsd, b"/a", 10));
        assert!(l.contains("n=$(stat -L -c %s -- '/a')"), "{l}");
        assert!(b.contains("n=$(stat -L -f %z -- '/a')"), "{b}");
        // (the directory branch counts entries with `wc -c`; the file one never)
        let file_part = |c: &str| c[c.find("elif [ -f").unwrap()..].to_string();
        assert!(!file_part(&l).contains("wc -c") && !file_part(&b).contains("wc -c"));
    }

    /// The whole command, with a home made for it: nothing real is at stake if
    /// a check is broken.
    #[cfg(unix)]
    #[test]
    fn a_delete_never_takes_the_home_or_what_is_above_it() {
        use std::os::unix::ffi::OsStrExt;
        let t = tempfile::tempdir().unwrap();
        let homes = t.path().join("홈 it's");
        let home = homes.join("u");
        std::fs::create_dir_all(home.join("docs")).unwrap();
        std::fs::write(home.join("docs/f"), "kept").unwrap();
        std::fs::write(homes.join("other"), "x").unwrap();
        std::fs::write(home.join("old"), "x").unwrap();
        std::os::unix::fs::symlink(&homes, t.path().join("link")).unwrap();
        let delete = |home: &std::path::Path, cwd: &std::path::Path, names: &[&[u8]]| {
            let c = delete_cmd(cwd.as_os_str().as_bytes(), names);
            let mut child = std::process::Command::new("sh")
                .arg("-c")
                .arg(std::ffi::OsStr::from_bytes(&c))
                .env("HOME", home)
                .current_dir(t.path())
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            // (its stdin stays open: that is the connection)
            let _open = child.stdin.take();
            child.wait().unwrap().code()
        };
        let whole = || {
            assert_eq!(std::fs::read(home.join("docs/f")).unwrap(), b"kept");
            assert!(homes.join("other").exists() && home.join("old").exists());
        };
        let top = "홈 it's".as_bytes();
        let link = t.path().join("link");
        let cases: [(&std::path::Path, &[&[u8]]); 5] = [
            (&homes, &[b"u"]),
            (t.path(), &[top]),
            (&link, &[b"u"]),
            // one of several stops them all
            (&homes, &[b"other", b"u"]),
            (&link, &[b"other", b"u"]),
        ];
        for (cwd, names) in cases {
            assert_eq!(delete(&home, cwd, names), Some(DELETE_PROTECTED), "{cwd:?}");
            whole();
        }
        // a home that cannot be told
        for unknown in ["".as_ref(), t.path().join("gone").as_path()] {
            let code = delete(unknown, &homes, &[b"other"]);
            assert_eq!(code, Some(DELETE_NO_HOME), "{unknown:?}");
            whole();
        }
        // a folder that is not there
        let gone = delete(&home, &t.path().join("no such"), &[b"other"]);
        assert_eq!(gone, Some(DELETE_NO_CWD));
        whole();
        // what may go goes, in the home and beside it, and a link as a link
        assert_eq!(delete(&home, &home, &[b"old"]), Some(0));
        assert_eq!(delete(&home, &homes, &[b"other"]), Some(0));
        assert_eq!(delete(&home, t.path(), &[b"link"]), Some(0));
        assert!(!home.join("old").exists() && !homes.join("other").exists());
        assert!(!link.exists() && home.join("docs/f").exists());
    }

    #[test]
    fn delete_cmd_resolves_physical_paths_and_checks_before_rm() {
        let c = s(delete_cmd(b"/srv/it's", &[b"a b", b"-r", b"x\ny"]));
        assert!(
            c.contains(
                "h=$(cd -- \"$HOME\" 2>/dev/null && pwd -P && echo x) || exit 40; h=${h%?x}"
            ),
            "{c}"
        );
        assert!(
            c.contains("c=$(cd -- '/srv/it'\\''s' && pwd -P && echo x) || exit 41; c=${c%?x}"),
            "{c}"
        );
        assert!(c.contains("for n in 'a b' '-r' 'x\ny'; do"), "{c}");
        assert!(c.contains("case \"$h/\" in \"$t\"/*)"), "{c}");
        assert!(c.contains("exit 42"), "{c}");
        assert!(
            c.contains(
                "cd -- \"$c\" || exit 41\nexec 3<&0; ( exec rm -rf -- 'a b' '-r' 'x\ny' ) &"
            ),
            "{c}"
        );
        let rm = c.find("rm -rf").unwrap();
        assert!(c.find("exit 42").unwrap() < rm && c.find("exit 41").unwrap() < rm);
        assert_eq!(
            (DELETE_NO_HOME, DELETE_NO_CWD, DELETE_PROTECTED),
            (40, 41, 42)
        );
    }

    #[test]
    fn stamp_cmd_prints_inode_mtime_size_and_checksum_following_links() {
        assert_eq!(
            s(stamp_cmd(&RemoteOs::Linux, b"/d/it's")),
            "f='/d/it'\\''s'; [ -f \"$f\" ] && s=$(stat -L -c '%i %.9Y %.9Z %s %a %u %g' -- \"$f\" 2>/dev/null || stat -L -c '%i %Y %Z %s %a %u %g' -- \"$f\") && k=$(cksum < \"$f\") && [ \"$(stat -L -c '%i %.9Y %.9Z %s %a %u %g' -- \"$f\" 2>/dev/null || stat -L -c '%i %Y %Z %s %a %u %g' -- \"$f\")\" = \"$s\" ] || { echo 'not a readable regular file' >&2; exit 1; }; printf '%s %s' \"$s\" \"$k\""
        );
        assert!(
            s(stamp_cmd(&RemoteOs::Bsd, b"/x"))
                .contains("stat -L -f '%i %Fm %Fc %z %Lp %u %g' -- \"$f\" 2>/dev/null || stat -L -f '%i %m %c %z %Lp %u %g' -- \"$f\"")
        );
    }

    #[test]
    fn resolve_and_mktemp_cmds() {
        let c = s(resolve_cmd(b"/d/it's"));
        assert!(c.starts_with("p='/d/it'\\''s'; n=0\n"), "{c}");
        assert!(c.contains("while [ -L \"$p\" ]"), "{c}");
        assert!(c.contains("readlink -- \"$p\""), "{c}");
        assert!(
            c.contains("d=$(cd -- \"$d\" && pwd -P && echo x) || exit 1; d=${d%?x}"),
            "{c}"
        );
        assert!(c.ends_with("printf '%s\\0' \"$p\""), "{c}");
        let l = s(mktemp_cmd(&RemoteOs::Linux, b"/srv/it's"));
        for part in [
            "me=$(id -u) && [ -n \"$me\" ] || exit 1; chk() { ",
            "o=$(find \"$1\" -prune \\( -user 0 -o -user \"$me\" \\)) || exit 1; [ -n \"$o\" ] || exit 37; ",
            "a=$(ls -ld -- \"$1\") || exit 1; case $a in ??????????+*) exit 37;; esac; ",
            "k=$(find \"$1\" -prune -perm -1000) || exit 1; [ -z \"$k\" ] || return 0; ",
            "w=$(find \"$1\" -prune -perm -0002) || exit 1; [ -z \"$w\" ] || exit 37; ",
            "w=$(find \"$1\" -prune -perm -0020) || exit 1; [ -n \"$w\" ] || return 0; ",
            "g=$(stat -c %g -- \"$1\") || exit 37; ",
            "u=$(id -un) && [ -n \"$u\" ] && [ \"$g\" = \"$(id -g)\" ] && [ \"$(id -gn)\" = \"$u\" ]",
            "e=$(getent group \"$g\") || exit 37; case $e in *:) ;; *) exit 37;; esac; ",
            "p=$(getent passwd) && [ -n \"$p\" ] || exit 37; ",
            "o=$(printf '%s\\n' \"$p\" | awk -F: -v g=\"$g\" -v u=\"$u\" '$4 == g && $1 != u') \
             || exit 37; [ -z \"$o\" ] || exit 37; }; ",
            "c='/srv/it'\\''s'; while :; do chk \"$c\"; [ \"$c\" = / ] && break; c=${c%/*}; \
             [ -n \"$c\" ] || c=/; done; ",
        ] {
            assert!(l.contains(part), "missing {part}\nin {l}");
        }
        let b = s(mktemp_cmd(&RemoteOs::Bsd, b"/srv"));
        assert!(
            b.contains("if a=$(ls -lde -- \"$1\" 2>/dev/null); then"),
            "{b}"
        );
        assert!(b.contains("g=$(stat -f %g -- \"$1\")"), "{b}");
        assert!(
            l.ends_with(
                "t=$(mktemp '/srv/it'\\''s/.hdir-edit.XXXXXX') || exit 1; printf '%s\\0' \"$t\""
            ),
            "{l}"
        );
        let root = s(mktemp_cmd(&RemoteOs::Bsd, b"/"));
        assert!(root.contains("c='/'; while :;"), "{root}");
        assert!(
            root.ends_with("t=$(mktemp '/.hdir-edit.XXXXXX') || exit 1; printf '%s\\0' \"$t\"")
        );
        assert_eq!(UNSAFE_DIR, 37);
    }

    #[test]
    fn replace_cmd_checks_size_owner_applies_mode_then_moves_or_rewrites_in_place() {
        let l = s(replace_cmd(
            &RemoteOs::Linux,
            b"/d/.hdir-edit.AB",
            b"/d/it's",
            42,
            b"7 99 98 42 640 501 20 1234 42",
        ));
        assert!(
            l.starts_with("t='/d/.hdir-edit.AB'; o='/d/it'\\''s'\n"),
            "{l}"
        );
        assert!(
            l.contains("[ \"$(wc -c < \"$t\" | tr -d ' ')\" = 42 ] || exit 31"),
            "{l}"
        );
        assert!(
            l.contains("m=$(stat -c '%a %h %u %g' -- \"$o\") || exit 1; set -- $m"),
            "{l}"
        );
        assert!(l.contains("exit 32"), "{l}");
        assert!(l.contains("chmod \"$1\" \"$t\" || exit 1\n"), "{l}");
        assert!(l.contains("mv -- \"$t\" \"$o\"\nfi"), "{l}");
        assert!(l.contains("if [ \"$2\" -gt 1 ]; then\n"), "{l}");
        assert!(
            l.contains("b=$(mktemp \"${o%/*}/.hdir-bak.XXXXXX\") || exit 1"),
            "{l}"
        );
        let (bak, write) = (
            l.find("cp -- \"$o\" \"$b\"").unwrap(),
            l.find("cat --").unwrap(),
        );
        assert!(bak < write, "backup before the in-place write");
        assert!(
            l.contains("cp -- \"$b\" \"$o\"; then rm -f -- \"$b\"; exit 33"),
            "{l}"
        );
        assert!(l.contains("printf '%s\\0' \"$b\"; exit 34"), "{l}");
        assert!(l.find("exit 31").unwrap() < l.find("cat --").unwrap());
        assert!(
            l.contains(
                "same() { [ -f \"$o\" ] && s=$(stat -L -c '%i %.9Y %.9Z %s %a %u %g' -- \"$o\" 2>/dev/null || stat -L -c '%i %Y %Z %s %a %u %g' -- \"$o\") && k=$(cksum < \"$o\") && [ \"$(stat -L -c '%i %.9Y %.9Z %s %a %u %g' -- \"$o\" 2>/dev/null || stat -L -c '%i %Y %Z %s %a %u %g' -- \"$o\")\" = \"$s\" ] && [ \"$s $k\" = '7 99 98 42 640 501 20 1234 42' ]; }\n"
            ),
            "{l}"
        );
        assert!(l.contains("exit 36; }\n"), "{l}");
        assert!(
            l.contains("pre() { [ \"$(stat -L -c '%i %.9Y %.9Z %s %a %u %g' -- \"$o\" 2>/dev/null || stat -L -c '%i %Y %Z %s %a %u %g' -- \"$o\")\" = '7 99 98 42 640 501 20' ]; }\n"),
            "{l}"
        );
        let pre = l.find("pre || changed\n").unwrap();
        assert!(
            pre < l.find("if [ \"$2\" -gt 1 ]").unwrap(),
            "before both branches"
        );
        // checked right before each write: after the backup, after chgrp/chmod
        let backup = l.find("cp -- \"$o\" \"$b\"").unwrap();
        let recheck_ln = l.find("same || { rm -f -- \"$b\"; changed; }").unwrap();
        assert!(backup < recheck_ln && recheck_ln < l.find("cat --").unwrap());
        let recheck_mv = l.find("same || changed\n").unwrap();
        assert!(l.find("chgrp").unwrap() < recheck_mv);
        assert!(
            recheck_mv < l.find("chmod \"$1\"").unwrap(),
            "private until checked"
        );
        assert!(l.find("chmod \"$1\"").unwrap() < l.find("mv --").unwrap());
        assert!(l.contains("g=$(stat -c %g -- \"$t\") || exit 1"), "{l}");
        assert!(
            l.contains("if [ \"$g\" != \"$4\" ]; then chgrp \"$4\" \"$t\" || exit 35; fi"),
            "{l}"
        );
        let (grp, mode, mv) = (
            l.find("chgrp").unwrap(),
            l.find("chmod \"$1\"").unwrap(),
            l.find("mv --").unwrap(),
        );
        assert!(grp < mode && mode < mv, "chgrp, then chmod, then mv");
        assert!(!l.contains("[ -L"), "no write-through-link branch any more");
        let b = s(replace_cmd(&RemoteOs::Bsd, b"/t", b"/o", 1, b"x"));
        assert!(b.contains("stat -f '%Lp %l %u %g' -- \"$o\""), "{b}");
        assert!(b.contains("g=$(stat -f %g -- \"$t\")"), "{b}");
        assert!(
            b.contains("s=$(stat -L -f '%i %Fm %Fc %z %Lp %u %g' -- \"$o\" 2>/dev/null || stat -L -f '%i %m %c %z %Lp %u %g' -- \"$o\")"),
            "{b}"
        );
        assert_eq!(
            (
                REPLACE_SIZE,
                REPLACE_NOT_OWNER,
                REPLACE_RESTORED,
                REPLACE_BACKUP_KEPT
            ),
            (31, 32, 33, 34)
        );
        assert_eq!(s(rm_file_cmd(b"/d/-x y")), "rm -f -- '/d/-x y'");
    }

    #[test]
    fn remote_shell_argv_runs_the_command_in_the_cwd_on_a_tty_over_the_master() {
        assert_eq!(
            unwrapped(remote_shell_argv(
                &t(Some(2222)),
                b"/srv/it's d",
                "ls -l\necho 한글"
            )),
            v(&[
                "ssh",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "-p",
                "2222",
                "-t",
                "--",
                "prod",
                "cd -- '/srv/it'\\''s d' && {\nls -l\necho 한글\n}"
            ])
        );
        // no BatchMode: the command itself may prompt on the tty
        let a = remote_shell_argv(&t(None), b"/", "top");
        assert!(!a.contains(&OsString::from("BatchMode=yes")));
        assert!(!a.contains(&OsString::from("-p")));
    }

    #[test]
    fn remote_tty_argv_keeps_going_from_home_when_the_folder_is_gone() {
        let a = remote_tty_argv(&t(None), b"/srv/it's d", "exec 'top'");
        assert_eq!(
            unwrapped(a.clone()).last().unwrap(),
            &OsString::from("cd -- '/srv/it'\\''s d' 2>/dev/null; {\nexec 'top'\n}")
        );
        let plain = remote_shell_argv(&t(None), b"/srv/it's d", "exec 'top'");
        assert_eq!(a[..a.len() - 1], plain[..plain.len() - 1]);
        assert!(a.contains(&OsString::from("-t")));
    }

    #[test]
    fn remote_tty_argv_bytes_takes_a_command_that_is_not_utf8() {
        let cmd = [b"sudoedit -- '/d/".as_slice(), &[0xff, b'x'], b"'"].concat();
        let a = remote_tty_argv_bytes(&t(None), b"/d", &cmd);
        let same = remote_tty_argv(&t(None), b"/d", "sudoedit -- '/d/x'");
        assert_eq!(a.len(), same.len());
        assert_eq!(a[..a.len() - 1], same[..same.len() - 1]);
        // the byte is spelled out, so the argv is plain text
        assert!(a.last().unwrap().to_string_lossy().contains("\\377"));
    }

    #[test]
    fn rmdir_cmd_quotes() {
        assert_eq!(s(rmdir_cmd(b"/d/-x y")), "rmdir -- '/d/-x y'");
    }

    #[test]
    fn scp_gets_no_host_that_reads_as_an_option() {
        for (host, ok) in [
            ("web", true),
            ("a-b@c-d", true),
            ("a@dom@h", true),
            ("", false),
            ("-oX=y", false),
            ("x@-oX=y", false),
            ("a@b@-oX=y", false),
            ("x@", false),
        ] {
            let t = SshTarget {
                host: host.into(),
                port: None,
                control_path: PathBuf::new(),
            };
            let got = remote_arg(&t, b"/a", ScpMode::Sftp, true);
            assert_eq!(got.is_ok(), ok, "{host}: {got:?}");
        }
    }

    #[test]
    fn config_argv_names_no_control_path_where_there_is_none() {
        let t = SshTarget {
            host: "box.example".into(),
            port: None,
            control_path: PathBuf::new(),
        };
        assert_eq!(
            crate::testutil::strs(&config_argv(&t)),
            ["ssh", "-G", "--", "box.example"]
        );
    }

    #[test]
    fn the_settings_are_asked_with_the_control_path_and_port_of_the_master() {
        let strs = crate::testutil::strs;
        assert_eq!(
            strs(&config_argv(&t(None))),
            ["ssh", "-G", "-o", "ControlPath=/c/cm-1", "--", "prod"]
        );
        assert_eq!(
            strs(&config_argv(&t(Some(2222)))),
            [
                "ssh",
                "-G",
                "-o",
                "ControlPath=/c/cm-1",
                "-p",
                "2222",
                "--",
                "prod"
            ]
        );
    }

    #[test]
    fn without_a_master_no_control_options_and_checks_are_real_logins() {
        let t = SshTarget {
            host: "web".into(),
            port: Some(2222),
            control_path: PathBuf::new(),
        };
        assert!(!uses_master(&t));
        let s = |v: Vec<OsString>| -> Vec<String> {
            v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        let ex = s(exec_argv(&t, b"ls"));
        assert!(!ex.iter().any(|a| a.starts_with("ControlPath")), "{ex:?}");
        assert_eq!(ex[..3], ["ssh", "-o", "BatchMode=yes"]);
        assert_eq!(s(check_argv(&t)), s(exec_argv(&t, b"exit 0")));
        let m = s(master_argv(&t));
        assert!(
            !m.iter().any(|a| a.contains("Control") || a == "-fN"),
            "{m:?}"
        );
        assert_eq!(m[m.len() - 3..], ["--", "web", "exit 0"]);
        let sh = s(remote_shell_argv(&t, b"/x", "ls"));
        assert!(!sh.iter().any(|a| a.starts_with("ControlPath")), "{sh:?}");
        let up = s(scp_argv(
            &Endpoint::Local(std::path::Path::new("/a")),
            &Endpoint::Remote(&t, b"/b"),
            ScpMode::Sftp,
        )
        .unwrap());
        assert!(!up.iter().any(|a| a.starts_with("ControlPath")), "{up:?}");
        // with a master nothing changed
        let m = SshTarget {
            control_path: PathBuf::from("/tmp/cm-%C"),
            ..t
        };
        assert!(uses_master(&m));
        assert!(s(exec_argv(&m, b"ls")).contains(&"ControlPath=/tmp/cm-%C".to_string()));
    }

    #[test]
    fn scp_routes_legacy_quoted() {
        let a = t(None);
        let up = scp_argv(
            &Endpoint::Local(Path::new("/l/f x")),
            &Endpoint::Remote(&a, b"/r/d"),
            ScpMode::Legacy,
        )
        .unwrap();
        assert_eq!(
            up,
            v(&[
                "scp",
                "-rp",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "--",
                "/l/f x",
                "prod:'/r/d'"
            ])
        );
        let b = t(Some(2222));
        let down = scp_argv(
            &Endpoint::Remote(&b, b"/r/it's"),
            &Endpoint::Local(Path::new("/l")),
            ScpMode::Legacy,
        )
        .unwrap();
        assert_eq!(
            down,
            v(&[
                "scp",
                "-rp",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "-P",
                "2222",
                "--",
                "prod:'/r/it'\\''s'",
                "/l"
            ])
        );
        let mut c = t(None);
        c.host = "other".into();
        c.control_path = PathBuf::from("/c/cm-2");
        let rr = scp_argv(
            &Endpoint::Remote(&a, b"/s"),
            &Endpoint::Remote(&c, b"/d"),
            ScpMode::Legacy,
        )
        .unwrap();
        // distinct masters: none is used (a path would be applied to the wrong
        // host, and without one the ssh config could turn sharing on)
        assert_eq!(
            rr,
            v(&[
                "scp",
                "-3",
                "-rp",
                "-o",
                "ControlPath=none",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "--",
                "prod:'/s'",
                "other:'/d'"
            ])
        );
        let same = scp_argv(
            &Endpoint::Remote(&a, b"/s"),
            &Endpoint::Remote(&a, b"/d"),
            ScpMode::Legacy,
        )
        .unwrap();
        assert_eq!(
            same,
            v(&[
                "scp",
                "-3",
                "-rp",
                "-o",
                "ControlPath=/c/cm-1",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=2",
                "--",
                "prod:'/s'",
                "prod:'/d'"
            ])
        );
    }

    #[test]
    fn scp_mode_detection() {
        use ScpMode::*;
        let m = scp_mode_from_version;
        assert_eq!(
            m("OpenSSH_9.6p1 Ubuntu-3ubuntu13.20, OpenSSL 3.0.13\n"),
            Sftp
        );
        assert_eq!(m("OpenSSH_10.4p1, OpenSSL 3.6.4"), Sftp);
        assert_eq!(m("OpenSSH_9.0p1"), Sftp);
        assert_eq!(m("OpenSSH_8.9p1 Ubuntu"), Legacy);
        assert_eq!(m("OpenSSH_7.4p1, OpenSSL 1.0.2k-fips"), Legacy);
        assert_eq!(m("OpenSSH_for_Windows_9.5p2, LibreSSL 3.8.2"), Sftp);
        assert_eq!(m("OpenSSH_for_Windows_8.1p1, LibreSSL 3.0.2"), Legacy);
        // unparsable output: assume a modern (sftp) scp
        assert_eq!(m(""), Sftp);
        assert_eq!(m("dropbear v2022.83"), Sftp);
    }

    #[test]
    fn sftp_glob_escape_rules() {
        assert_eq!(sftp_glob_escape(b"/a b/it's$x"), b"/a b/it's$x");
        assert_eq!(sftp_glob_escape(b"star*"), b"star\\*");
        assert_eq!(sftp_glob_escape(b"q?[a]\\x"), b"q\\?\\[a\\]\\\\x");
        // braces / tilde / percent are not glob syntax for sftp scp (verified)
        assert_eq!(sftp_glob_escape(b"{a,b}~%"), b"{a,b}~%");
        assert_eq!(
            sftp_glob_escape("한글 파일".as_bytes()),
            "한글 파일".as_bytes()
        );
    }

    #[cfg(unix)]
    #[test]
    fn scp_sftp_source_escaped_dest_raw() {
        let a = t(None);
        let up = scp_argv(
            &Endpoint::Local(Path::new("/l/f x")),
            &Endpoint::Remote(&a, b"/r/it's d*r"),
            ScpMode::Sftp,
        )
        .unwrap();
        // destination of an upload is not globbed by sftp: raw, no quotes
        assert_eq!(up[up.len() - 1], OsString::from("prod:/r/it's d*r"));
        let down = scp_argv(
            &Endpoint::Remote(&a, b"/r/it's *.txt"),
            &Endpoint::Local(Path::new("/l")),
            ScpMode::Sftp,
        )
        .unwrap();
        assert_eq!(down[down.len() - 2], OsString::from("prod:/r/it's \\*.txt"));
        let rr = scp_argv(
            &Endpoint::Remote(&a, b"/s[1]"),
            &Endpoint::Remote(&a, b"/d[1]"),
            ScpMode::Sftp,
        )
        .unwrap();
        assert_eq!(rr[rr.len() - 2], OsString::from("prod:/s\\[1\\]"));
        assert_eq!(rr[rr.len() - 1], OsString::from("prod:/d[1]"));
        assert!(!rr.contains(&OsString::from("-O")));
    }

    #[test]
    fn scp_errors_and_edge() {
        let a = t(None);
        assert!(
            scp_argv(
                &Endpoint::Local(Path::new("/a")),
                &Endpoint::Local(Path::new("/b")),
                ScpMode::Sftp
            )
            .is_err()
        );
        let mut bad = t(None);
        bad.host = "-oProxyCommand=x".into();
        assert!(
            scp_argv(
                &Endpoint::Local(Path::new("/a")),
                &Endpoint::Remote(&bad, b"/d"),
                ScpMode::Sftp
            )
            .is_err()
        );
        let mut c = t(Some(1));
        c.host = "o".into();
        c.control_path = PathBuf::from("/c/cm-2");
        assert!(
            scp_argv(
                &Endpoint::Remote(&a, b"/s"),
                &Endpoint::Remote(&c, b"/d"),
                ScpMode::Sftp
            )
            .is_err()
        );
        let r = scp_argv(
            &Endpoint::Local(Path::new("a:b")),
            &Endpoint::Remote(&a, b"/d"),
            ScpMode::Sftp,
        )
        .unwrap();
        #[cfg(unix)]
        assert_eq!(r[r.len() - 2], OsString::from("./a:b"));
        #[cfg(windows)]
        assert_eq!(r[r.len() - 2], OsString::from(r".\a:b"));
    }

    #[cfg(windows)]
    #[test]
    fn scp_windows_local_paths_stay_local() {
        let a = t(None);
        // absolute drive paths are passed natively (Win32-OpenSSH scp treats a
        // single-letter drive prefix as local, not as host "C")
        let up = scp_argv(
            &Endpoint::Local(Path::new(r"C:\Users\x\f.txt")),
            &Endpoint::Remote(&a, b"/r/d"),
            ScpMode::Legacy,
        )
        .unwrap();
        assert_eq!(up[up.len() - 2], OsString::from(r"C:\Users\x\f.txt"));
        let down = scp_argv(
            &Endpoint::Remote(&a, b"/r/f"),
            &Endpoint::Local(Path::new(r"D:\한글 dir")),
            ScpMode::Legacy,
        )
        .unwrap();
        assert_eq!(down[down.len() - 1], OsString::from(r"D:\한글 dir"));
        // relative path with a colon in its first component is made explicit
        let rel = scp_argv(
            &Endpoint::Local(Path::new(r"a:b\f")),
            &Endpoint::Remote(&a, b"/d"),
            ScpMode::Legacy,
        )
        .unwrap();
        assert_eq!(rel[rel.len() - 2], OsString::from(r".\a:b\f"));
        // remote side stays POSIX-quoted
        assert_eq!(up[up.len() - 1], OsString::from("prod:'/r/d'"));
    }

    #[cfg(windows)]
    #[test]
    fn windows_remote_quote_uses_utf8_of_local_names() {
        let a = t(None);
        let r = scp_argv(
            &Endpoint::Local(Path::new(r"C:\x")),
            &Endpoint::Remote(&a, "/r/한 글's".as_bytes()),
            ScpMode::Legacy,
        )
        .unwrap();
        assert_eq!(r[r.len() - 1], OsString::from("prod:'/r/한 글'\\''s'"));
    }

    /// Real round trip against a server (manual):
    /// `HDIR_SCP_HOST=user@host cargo test --lib scp_real -- --ignored`.
    /// Uploads and downloads files with hostile names using the built argv.
    #[cfg(unix)]
    #[test]
    #[ignore]
    fn scp_real_round_trip() {
        use std::process::Command;
        let Ok(host) = std::env::var("HDIR_SCP_HOST") else {
            return;
        };
        let ver = Command::new("ssh").arg("-V").output().unwrap();
        let mode = scp_mode_from_version(&String::from_utf8_lossy(&ver.stderr));
        let tgt = SshTarget {
            host,
            port: None,
            control_path: PathBuf::from("/nonexistent/hdir-cm"),
        };
        let run = |argv: Vec<OsString>| {
            // ControlPath points nowhere: ssh just opens a normal connection
            let o = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
            assert!(
                o.status.success(),
                "{argv:?}: {}",
                String::from_utf8_lossy(&o.stderr)
            );
        };
        let sh = |cmd: &[u8]| {
            Command::new("ssh")
                .arg("--")
                .arg(&tgt.host)
                .arg(os_from_bytes(cmd.to_vec()))
                .output()
                .unwrap()
        };
        let base = b"/tmp/hdir-scp-test";
        let rdir = b"/tmp/hdir-scp-test/d ir's $x*";
        assert!(
            sh(&cat(&[b"mkdir -p -- ", &sh_quote(rdir)]))
                .status
                .success()
        );
        let names = [
            "a b",
            "it's",
            "dollar$HOME",
            "star*",
            "q?m",
            "br[ack]et",
            "back\\slash",
            "한글 파일",
            "-dash",
        ];
        let local = tempfile::tempdir().unwrap();
        // decoys that a wrongly-expanded glob would also fetch
        let decoys = ["starX", "q.m", "back-slash"];
        for n in names.iter().chain(decoys.iter()) {
            std::fs::write(local.path().join(n), n).unwrap();
        }
        for n in names.iter().chain(decoys.iter()) {
            run(scp_argv(
                &Endpoint::Local(&local.path().join(n)),
                &Endpoint::Remote(&tgt, rdir),
                mode,
            )
            .unwrap());
        }
        let back = tempfile::tempdir().unwrap();
        for n in names {
            let mut rp = rdir.to_vec();
            rp.push(b'/');
            rp.extend_from_slice(n.as_bytes());
            run(scp_argv(
                &Endpoint::Remote(&tgt, &rp),
                &Endpoint::Local(back.path()),
                mode,
            )
            .unwrap());
            assert_eq!(std::fs::read_to_string(back.path().join(n)).unwrap(), n);
        }
        // exactly the names we sent exist remotely, and nothing was fetched twice
        let got = sh(&cat(&[b"ls -1A -- ", &sh_quote(rdir)])).stdout;
        let mut have: Vec<String> = String::from_utf8(got)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        have.sort();
        let mut want: Vec<String> = names
            .iter()
            .chain(decoys.iter())
            .map(|s| s.to_string())
            .collect();
        want.sort();
        assert_eq!(have, want);
        assert_eq!(std::fs::read_dir(back.path()).unwrap().count(), names.len());
        sh(&cat(&[b"rm -rf -- ", &sh_quote(base)]));
    }

    #[cfg(unix)]
    #[test]
    fn a_recursive_remote_chmod_goes_on_past_a_failure_and_reports_it() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        std::fs::create_dir(&d).unwrap();
        let missing = t.path().join("missing");
        for mode in [0o755, 0o644] {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
            let paths = [&missing, &d].map(|p| p.as_os_str().as_encoded_bytes());
            let cmd = String::from_utf8(chmod_cmd(mode, true, &paths)).unwrap();
            let out = std::process::Command::new("sh")
                .args(["-c", &cmd])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(1), "{cmd}");
            assert_eq!(std::fs::metadata(&d).unwrap().mode() & 0o777, mode);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_recursive_remote_chmod_without_x_reaches_the_contents_and_skips_links() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root goes in anyway");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d 'x'");
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("sub").join("f"), "f").unwrap();
        let outside = t.path().join("outside");
        std::fs::write(&outside, "o").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&outside, d.join("link")).unwrap();
        let p = d.as_os_str().as_encoded_bytes();
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(std::ffi::OsStr::new(
                &String::from_utf8(chmod_cmd(0o644, true, &[p])).unwrap(),
            ))
            .output()
            .unwrap();
        let mode = |p: &std::path::Path| std::fs::symlink_metadata(p).unwrap().mode() & 0o777;
        // let the test look inside again
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(d.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(mode(&d.join("sub").join("f")), 0o644);
        assert_eq!(mode(&outside), 0o600);
        // and back: 755 -R opens shut folders before going in
        for p in [d.join("sub"), d.clone()] {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(std::ffi::OsStr::new(
                &String::from_utf8(chmod_cmd(0o755, true, &[p])).unwrap(),
            ))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(mode(&d), 0o755);
        assert_eq!(mode(&d.join("sub").join("f")), 0o755);
        assert_eq!(mode(&outside), 0o600);
    }

    #[test]
    fn chmod_chown_toggle_exec_and_symlink_cmds_escape_paths() {
        let p1 = b"/srv/a b/it's.sh";
        let p2 = b"/srv/-dash";
        let c = String::from_utf8(chmod_cmd(0o755, false, &[p1, p2])).unwrap();
        assert!(c.contains("'/srv/a b/it'\\''s.sh' '/srv/-dash'"), "{c}");
        assert!(c.contains("[ -L \"$p\" ]"), "{c}");
        assert!(c.contains("chmod -- 0755 \"$p\" || rc=1"), "{c}");

        let cr = String::from_utf8(chmod_cmd(0o644, true, &[p1])).unwrap();
        // contents first (-depth), links skipped, never `chmod -R`
        assert!(
            cr.contains("find \"$p\" -depth ! -type l -exec chmod 0644 {} + || rc=1"),
            "{cr}"
        );
        assert!(!cr.contains("chmod -R"), "{cr}");
        let up = String::from_utf8(chmod_cmd(0o755, true, &[p1])).unwrap();
        assert!(up.contains("chmod -R -- 0755 \"$p\" || rc=1"), "{up}");

        let te = String::from_utf8(toggle_exec_cmd(&[p1])).unwrap();
        assert!(te.contains("'/srv/a b/it'\\''s.sh'"), "{te}");
        assert!(te.contains("[ -L \"$p\" ]"), "{te}");
        assert!(te.contains("*x*|*s*|*t*) chmod -- a-x"), "{te}");
        assert!(te.contains("*) chmod -- a+x"), "{te}");

        let co = String::from_utf8(chown_cmd("alice:staff", true, &[p1])).unwrap();
        assert!(
            co.contains("chown -R -h -- 'alice:staff' \"$p\" || rc=1"),
            "{co}"
        );
        assert!(co.contains("'/srv/a b/it'\\''s.sh'"), "{co}");

        let ln = String::from_utf8(symlink_cmd(p1, b"/srv/link name")).unwrap();
        assert!(
            ln.contains("[ -e '/srv/link name' ] || [ -L '/srv/link name' ]"),
            "{ln}"
        );
        assert!(
            ln.contains("ln -s -- '/srv/a b/it'\\''s.sh' '/srv/link name'"),
            "{ln}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_perm_cmds_behave_correctly_under_posix_sh() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::process::Command;

        let t = tempfile::tempdir().unwrap();
        let f = t.path().join("f.sh");
        std::fs::write(&f, "x").unwrap();
        // 0654: owner has NO x, group has x -> toggle_exec_cmd must remove x (matching local)
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o654)).unwrap();
        let cmd = toggle_exec_cmd(&[f.as_os_str().as_bytes()]);
        let st = Command::new("/bin/sh")
            .arg("-c")
            .arg(std::str::from_utf8(&cmd).unwrap())
            .status()
            .unwrap();
        assert!(st.success());
        assert_eq!(std::fs::metadata(&f).unwrap().mode() & 0o111, 0);

        // chmod_cmd skips a symlink target
        let outside = t.path().join("out");
        std::fs::write(&outside, "x").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        let sym = t.path().join("sym");
        std::os::unix::fs::symlink(&outside, &sym).unwrap();
        let ccmd = chmod_cmd(0o777, false, &[sym.as_os_str().as_bytes()]);
        let st = Command::new("/bin/sh")
            .arg("-c")
            .arg(std::str::from_utf8(&ccmd).unwrap())
            .status()
            .unwrap();
        assert!(st.success());
        assert_eq!(std::fs::metadata(&outside).unwrap().mode() & 0o777, 0o600);

        // symlink_cmd refuses an existing directory instead of placing a link inside it
        let dir = t.path().join("existing_dir");
        std::fs::create_dir(&dir).unwrap();
        let lcmd = symlink_cmd(f.as_os_str().as_bytes(), dir.as_os_str().as_bytes());
        let st = Command::new("/bin/sh")
            .arg("-c")
            .arg(std::str::from_utf8(&lcmd).unwrap())
            .status()
            .unwrap();
        assert!(!st.success());
        assert!(!dir.join("f.sh").exists());
    }
}

#[cfg(test)]
mod login_shell_tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt as _;

    fn target() -> SshTarget {
        SshTarget {
            host: "u@h".into(),
            port: Some(2222),
            control_path: PathBuf::from("/c/cm-1"),
        }
    }

    /// The command as the server's `sh` gets it.
    fn script(cwd: &[u8]) -> Vec<u8> {
        let argv = remote_login_shell_argv(&target(), cwd);
        login_unwrap(argv.last().unwrap().as_encoded_bytes()).unwrap()
    }

    #[test]
    fn the_users_login_shell_runs_on_a_tty_in_the_folder() {
        let argv = remote_login_shell_argv(&target(), b"/srv");
        assert_eq!(argv[0], "ssh");
        assert!(argv.iter().any(|a| a == "-t"));
        assert!(!argv.iter().any(|a| a == "BatchMode=yes"));
        let n = argv.len();
        assert_eq!(argv[n - 3], "--");
        assert_eq!(argv[n - 2], "u@h");
        assert_eq!(
            String::from_utf8(script(b"/srv")).unwrap(),
            "cd -- '/srv' || { printf '%s\\n' '서버에서 폴더를 열 수 없음: /srv. 로그인 폴더에서 엽니다'; cd; }; \
HDIR_SUBSHELL=1; export HDIR_SUBSHELL; exec \"${SHELL:-/bin/sh}\" -l"
        );
    }

    #[test]
    fn the_panels_shell_says_first_which_process_it_is() {
        let read = |truecolor| {
            let argv = remote_panel_shell_argv(&target(), b"/srv", truecolor);
            let at = argv.iter().position(|a| a == "-e").unwrap();
            assert_eq!(argv[at + 1], "none", "`~` is the shell's too");
            assert!(at < argv.iter().position(|a| a == "--").unwrap());
            login_unwrap(argv.last().unwrap().as_encoded_bytes()).unwrap()
        };
        let plain = [crate::shellpane::server::report_script(), &script(b"/srv")].concat();
        assert_eq!(read(false), plain);
        let coloured = String::from_utf8(read(true)).unwrap();
        assert!(coloured.contains("COLORTERM=truecolor; export COLORTERM; cd -- '/srv'"));
    }

    #[test]
    fn an_odd_folder_name_stays_one_word() {
        for name in [
            &b"/a b"[..],
            "/한글".as_bytes(),
            b"/it's \"x\"",
            b"/new\nline",
            b"-dash",
            b"/$(touch x)`y`;z",
        ] {
            let s = script(name);
            let want = [b"cd -- ".as_slice(), &sh_quote(name), b" || {"].concat();
            assert!(s.starts_with(&want), "{:?}", String::from_utf8_lossy(&s));
        }
    }

    /// The script run by a real `sh`, with a fake shell of the user's.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_gone_is_said_and_the_shell_starts_in_the_login_folder() {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        let shell = home.join("shell");
        crate::testutil::write_script(
            &shell,
            "#!/bin/sh\necho \"at=$(pwd) mark=$HDIR_SUBSHELL args=$*\"\n",
        );
        // the control character is one a terminal would act on
        let gone = "/no such/it's $(x) `y` \x1b[2J 한글";
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(&script(gone.as_bytes())))
            .env("HOME", &home)
            .env("SHELL", &shell)
            .current_dir("/")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            said,
            format!(
                "서버에서 폴더를 열 수 없음: /no such/it's $(x) `y` ?[2J 한글. 로그인 폴더에서 엽니다\n\
                 at={} mark=1 args=-l\n",
                home.display()
            )
        );
        assert!(out.status.success());
    }

    /// Without a HOME the shell stays where `ssh` started it, which the same
    /// words name.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_gone_without_a_home_stays_in_the_login_folder() {
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(std::ffi::OsStr::from_bytes(&script(b"/no such")))
            .env_remove("HOME")
            .env("SHELL", "/bin/pwd")
            .current_dir("/usr")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            said.starts_with("서버에서 폴더를 열 수 없음: /no such. 로그인 폴더에서 엽니다\n"),
            "{said}"
        );
    }
}
