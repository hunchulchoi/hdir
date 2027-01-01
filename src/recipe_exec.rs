//! Doing the steps of a recipe that are commands (HDIR-571, docs/recipes.md
//! §4): here or on the server, with a time limit, their output line by line.
//! Everything here blocks: a worker only. What a `copy` sends goes through the
//! app's jobs, a log to its window.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::i18n::t;
use crate::ports::Proto;
use crate::recipe_plan::{end_of, remote_script, url_command};
use crate::recipe_run::Do;
use crate::recipe_secret::Secrets;
use crate::recipes::{Place, time_text};
use crate::services::Plan;
use crate::services_run::{self, Transport};
use crate::session::{RemoteSession, SessionError, Stream, StreamHandle};

/// How many lines of the output are kept.
pub const MAX_LINES: usize = 200;

/// What the commands of a run write: the last lines, for the screen.
#[derive(Debug, Clone, Default)]
pub struct Output {
    kept: Arc<Mutex<Tail>>,
    secrets: Arc<Secrets>,
}

#[derive(Debug, Default)]
struct Tail {
    lines: VecDeque<String>,
    /// Lines so far, those that are gone included.
    count: u64,
}

/// Of one line of output more is not kept.
const MAX_LINE: usize = 1000;

impl Output {
    /// `secrets` are blotted out of all that is put in.
    pub fn without(secrets: Secrets) -> Output {
        Output {
            kept: Arc::default(),
            secrets: Arc::new(secrets),
        }
    }

    /// `text` as it may be shown and written down.
    pub fn blot(&self, text: &str) -> String {
        self.secrets.blot(text)
    }

    fn tail(&self) -> std::sync::MutexGuard<'_, Tail> {
        self.kept.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn lines(&self) -> Vec<String> {
        self.tail().lines.iter().cloned().collect()
    }

    /// How many lines there were so far: whether there is something new.
    pub fn count(&self) -> u64 {
        self.tail().count
    }

    pub fn push(&self, line: &[u8]) {
        // (a Windows program may write in the code page of its console)
        let line = match std::str::from_utf8(line) {
            Ok(text) => self.blot(text),
            Err(_) => self.blot(&crate::ports::decode_output(line)),
        };
        // a line that was written over again and again: how it was in the end
        let last = (line.rsplit('\r')).find(|l| !l.trim().is_empty());
        let cut: String = last.unwrap_or("").chars().take(4 * MAX_LINE).collect();
        let plain = (crate::ansi::parse_lines(&cut).first()).map(crate::ansi::plain);
        let mut tail = self.tail();
        if tail.lines.len() >= MAX_LINES {
            tail.lines.pop_front();
        }
        // (once more: there may have been colours in it)
        let line = self.blot(&plain.unwrap_or_default());
        let line = line.chars().take(MAX_LINE).collect();
        tail.lines.push_back(line);
        tail.count += 1;
    }
}

/// Where the commands are run.
#[derive(Clone)]
pub struct Hands {
    pub session: Arc<RemoteSession>,
    pub services: Arc<dyn Transport>,
    pub docker: Arc<dyn crate::docker_run::Transport>,
    /// Where a command on this computer starts.
    pub base: PathBuf,
    /// See [`crate::recipes::Recipe::of_folder`].
    pub of_folder: bool,
    /// What runs it.
    pub shell: OsString,
    /// Where the server was when the person was asked; empty: not known.
    pub address: String,
    /// The program of a `sync`.
    pub rsync: OsString,
}

impl Hands {
    /// Why nothing more may go to the server: its name leads elsewhere now
    /// (`~/.ssh/config` was changed). ssh itself would just go there.
    /// Blocking.
    pub fn moved(&self) -> Option<String> {
        if self.address.is_empty() {
            return None;
        }
        let was = &self.address;
        let Some(now) = self.session.address() else {
            return Some(crate::recipe_text::no_address().into());
        };
        (now != *was).then(|| {
            crate::tr!(
                "서버의 주소가 확인한 것과 다름: {now} (확인한 주소: {was})",
                "the server is not where it was when you were asked: {now} (was {was})"
            )
        })
    }
}

/// How a step went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Went {
    Done,
    /// Done, but these stay on the server: they came while a `sync` was under
    /// way, or are folders with something else in them.
    Left(Vec<Vec<u8>>),
    Failed(String),
    /// It could not be started: nothing was done.
    NotRun(String),
    /// `sudo` may ask for a password: to be run on the terminal, and its exit
    /// code is how the step went.
    Terminal(Vec<OsString>),
    /// A `sync` found something to delete on the server that the person was
    /// not told of, and did nothing.
    Deletes(crate::recipe_sync::Counts),
    /// A copy or a log: not for a worker.
    NotHere,
}

/// What runs a local command: always the same, whatever shell the person uses.
pub fn local_shell() -> OsString {
    crate::cmdline::default_shell(None, std::env::var_os("PATH"), cfg!(windows))
}

/// How a program ended.
enum Ended {
    /// `sudo`: it said something, which without a terminal is that it cannot
    /// ask.
    Code {
        code: Option<i32>,
        sudo: bool,
    },
    TimedOut,
    Cancelled,
    /// The connection is gone, and how the command went is not known. What
    /// ssh said last.
    Lost(String),
}

enum Ev {
    Line { text: Vec<u8>, err: bool },
    Closed,
}

/// Lines longer than this are taken in pieces.
const PIECE: usize = 64 * 1024;

/// Hand over what comes from `pipe`, line by line. When nobody takes it any
/// more it is read all the same: a program left running would be ended by the
/// first thing it writes into a closed pipe.
fn read_lines(mut pipe: Box<dyn Read + Send>, err: bool, to: SyncSender<Ev>) {
    std::thread::spawn(move || {
        let mut line = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n @ 1..) = pipe.read(&mut buf) {
            for piece in buf[..n].split_inclusive(|b| *b == b'\n') {
                line.extend_from_slice(piece);
                let whole = line.last() == Some(&b'\n');
                if whole {
                    line.pop();
                }
                if whole || line.len() >= PIECE {
                    let text = std::mem::take(&mut line);
                    let _ = to.send(Ev::Line { text, err });
                }
            }
        }
        if !line.is_empty() {
            let _ = to.send(Ev::Line { text: line, err });
        }
        let _ = to.send(Ev::Closed);
    });
}

/// After its end, a program's output is waited for this long at most, and no
/// longer than it stays silent for [`QUIET`].
const GRACE: Duration = crate::monitor_remote::READ_GRACE;
const QUIET: Duration = Duration::from_millis(500);
/// How often the flags and the program are looked at.
const TURN: Duration = Duration::from_millis(20);

/// Follow `stream` to its end. `mark`: it is a [`remote_script`], whose last
/// line says how the command went; the end of the ssh alone says nothing.
fn follow(
    stream: Stream,
    mark: Option<&str>,
    limit: Duration,
    cancel: &AtomicBool,
    out: &Output,
) -> Ended {
    let start = Instant::now();
    let (tx, rx) = sync_channel(1024);
    read_lines(stream.stdout, false, tx.clone());
    read_lines(stream.stderr, true, tx);
    let handle = stream.handle;
    let (mut open, mut blank, mut sudo) = (2, false, false);
    let mut words = String::new();
    let mut looked = start;
    let mut heard = start;
    let mut ended: Option<(Option<i32>, Instant)> = None;
    loop {
        match rx.recv_timeout(TURN) {
            Ok(Ev::Line { text, err }) => {
                heard = Instant::now();
                if !err && let Some(mark) = mark {
                    if let Some(code) = end_of(&text, mark) {
                        // (it ends by itself, unless something holds it)
                        let _ = handle.wait_for(QUIET);
                        handle.kill();
                        let code = Some(code);
                        return Ended::Code { code, sudo };
                    }
                    // the empty line before the mark is not the command's
                    if std::mem::replace(&mut blank, text.is_empty()) {
                        out.push(b"");
                    }
                    if blank {
                        continue;
                    }
                }
                sudo |= text.starts_with(b"sudo:");
                if err && !text.trim_ascii().is_empty() {
                    words = String::from_utf8_lossy(&text).trim().to_string();
                }
                out.push(&text);
            }
            Ok(Ev::Closed) => open -= 1,
            Err(RecvTimeoutError::Timeout) => {}
            // (at once from now on)
            Err(RecvTimeoutError::Disconnected) => std::thread::sleep(TURN),
        }
        let cancelled = cancel.load(Ordering::Relaxed);
        if cancelled || (ended.is_none() && start.elapsed() >= limit) {
            stop(&*handle, &rx, open);
            return match cancelled {
                true => Ended::Cancelled,
                false => Ended::TimedOut,
            };
        }
        if ended.is_none() && (open == 0 || looked.elapsed() >= TURN) {
            looked = Instant::now();
            ended = handle.wait_for(Duration::ZERO).map(|code| (code, looked));
        }
        if let Some((code, at)) = ended {
            let silent = heard.max(at).elapsed() >= QUIET;
            // (what a server sent is all here soon: nobody holds its pipe)
            let held = mark.is_none() && at.elapsed() >= GRACE;
            if open == 0 || silent || held {
                return match mark {
                    None => Ended::Code { code, sudo },
                    Some(_) => Ended::Lost(words),
                };
            }
        }
    }
}

/// End the program and what it started. Once is not enough where one of them
/// is just being started (see [`crate::session::kill_group`]).
fn stop(handle: &dyn StreamHandle, rx: &Receiver<Ev>, mut open: usize) {
    let until = Instant::now() + crate::session::KILL_FOR;
    while open > 0 && Instant::now() < until {
        handle.kill();
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(Ev::Closed) => open -= 1,
            Ok(Ev::Line { .. }) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    handle.kill();
    let _ = handle.wait_for(QUIET);
}

/// A line that no command writes by chance.
fn new_mark() -> String {
    use std::hash::{BuildHasher, Hasher};
    let n = std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish();
    format!("@@hdir-end-{n:016x}")
}

fn on_the_server(
    command: &str,
    env: &[(String, OsString)],
    secrets: &Secrets,
    hands: &Hands,
    limit: Duration,
    cancel: &AtomicBool,
    out: &Output,
) -> Result<Ended, String> {
    let mark = new_mark();
    let script = remote_script(command, env, secrets, &mark);
    let stream = (hands.session.follow_stream(&script)).map_err(|e| e.message())?;
    if !secrets.is_empty() {
        // (on a thread: ssh takes them once it is connected. Where it does not
        // come to that, how it ends tells.)
        let (handle, lines) = (Arc::clone(&stream.handle), secrets.lines());
        let feed = std::thread::Builder::new().name("hdir-recipe-secret".into());
        if let Err(e) = feed.spawn(move || handle.feed(&lines)) {
            stream.handle.kill();
            return Err(e.to_string());
        }
    }
    Ok(follow(stream, Some(&mark), limit, cancel, out))
}

/// `command` for `shell`: ended by its first line that fails, as on the
/// server (of PowerShell only the last one counts), and with the variables
/// under the names that a recipe has for them.
fn local_argv(
    shell: &OsStr,
    command: &str,
    env: &[(String, OsString)],
    secrets: &Secrets,
) -> Vec<OsString> {
    use crate::cmdline::{ShellKind, shell_argv, shell_kind};
    match shell_kind(shell) {
        // `$HDIR_FILE` is a variable of its own there, and nothing would be
        // in it
        ShellKind::PowerShell => {
            let names = env.iter().map(|(name, _)| name.as_str());
            let own = (names.chain(secrets.names())).map(|name| format!("${name}=$env:{name};"));
            shell_argv(shell, &format!("{}{command}", own.collect::<String>()))
        }
        ShellKind::Posix => {
            let argv = [shell, OsStr::new("-ec"), OsStr::new(command)];
            argv.map(OsStr::to_os_string).to_vec()
        }
        _ => shell_argv(shell, command),
    }
}

fn here(
    command: &str,
    env: &[(String, OsString)],
    secrets: &Secrets,
    hands: &Hands,
    limit: Duration,
    cancel: &AtomicBool,
    out: &Output,
) -> Result<Ended, String> {
    let argv = local_argv(&hands.shell, command, env, secrets);
    let mut c = Command::new(&argv[0]);
    c.args(&argv[1..])
        .current_dir(&hands.base)
        .envs(env.iter().map(|(n, v)| (n, v)))
        .envs(secrets.vars());
    let stream = crate::session::stream_alone(c)?;
    Ok(follow(stream, None, limit, cancel, out))
}

/// Why a command that ended like this failed; `None`: it did not. Nothing of
/// what it wrote is in it: this goes into the record of failures.
fn failure(ended: Ended, limit: Duration) -> Option<String> {
    let time = time_text(limit);
    Some(match ended {
        Ended::Code { code: Some(0), .. } => return None,
        Ended::Code { code, sudo } => {
            let why = match code {
                Some(code) => crate::tr!("종료 코드 {code}", "exit code {code}"),
                None => t("신호를 받고 끝남", "ended by a signal").into(),
            };
            if sudo {
                let hint = t(
                    "sudo가 물을 터미널이 없음: service 단계를 쓰거나 sudo -n이 되게 하세요",
                    "sudo has no terminal to ask on: use a service step, or let sudo -n work",
                );
                format!("{why} · {hint}")
            } else {
                why
            }
        }
        Ended::TimedOut => crate::tr!(
            "{time} 안에 끝나지 않아 멈춤",
            "stopped: it did not end within {time}"
        ),
        Ended::Cancelled => crate::session::cancelled_msg().into(),
        Ended::Lost(said) => {
            let why = t(
                "연결이 끊겨 명령이 어떻게 끝났는지 모름",
                "the connection broke: how the command ended is not known",
            );
            match said.is_empty() {
                true => why.into(),
                false => format!("{why} ({})", crate::compare_view::sanitize_upto(&said, 200)),
            }
        }
    })
}

/// One look of a check.
enum Look {
    Passed,
    NotYet(String),
    /// Asking again is of no use.
    Never(String),
}

/// `look` until it passes, all in all no longer than `timeout`. It is given
/// the time that is left.
fn check(
    timeout: Duration,
    every: Duration,
    cancel: &AtomicBool,
    mut look: impl FnMut(Duration) -> Look,
) -> Went {
    let start = Instant::now();
    loop {
        let left = timeout.saturating_sub(start.elapsed());
        let why = match look(left) {
            Look::Passed => return Went::Done,
            Look::Never(why) => return Went::Failed(why),
            Look::NotYet(why) => why,
        };
        let cancelled = || cancel.load(Ordering::Relaxed);
        if !cancelled() && start.elapsed() + every >= timeout {
            let time = time_text(timeout);
            return Went::Failed(crate::tr!(
                "{time} 안에 통과하지 못함: {why}",
                "did not pass within {time}: {why}"
            ));
        }
        let next = Instant::now() + every;
        while !cancelled() && Instant::now() < next {
            std::thread::sleep(TURN.min(every));
        }
        if cancelled() {
            return Went::Failed(crate::session::cancelled_msg().into());
        }
    }
}

/// How a command of a check went.
fn looked(ended: Result<Ended, String>, limit: Duration) -> Look {
    match ended {
        Err(why) => Look::Never(why),
        Ok(Ended::TimedOut) => Look::NotYet(t("답이 없음", "no answer").into()),
        Ok(ended @ Ended::Lost(_)) => Look::Never(failure(ended, limit).unwrap_or_default()),
        Ok(ended) => failure(ended, limit).map_or(Look::Passed, Look::NotYet),
    }
}

/// Whether something listens on `port` of the server.
fn port_is_open(port: u16, hands: &Hands, left: Duration, cancel: &AtomicBool) -> Look {
    let command = crate::ports_remote::ports_cmd(&hands.session.os);
    let out = match crate::monitor_remote::run_bounded(&hands.session, &command, cancel, left) {
        Ok(out) => out,
        Err(why) => {
            return Look::NotYet(crate::tr!("포트 {port}: {why}", "port {port}: {why}"));
        }
    };
    if (out.stdout.split(|b| *b == b'\n')).any(|l| l == b"@@hdir:none") {
        let why = t(
            "서버에 ss, netstat, lsof가 모두 없어 포트를 볼 수 없음",
            "the server has no ss, netstat or lsof: ports cannot be seen",
        );
        return Look::Never(why.into());
    }
    let open = crate::ports_remote::parse_ports(&out.stdout)
        .rows
        .iter()
        .any(|r| matches!(r.proto, Proto::Tcp | Proto::Tcp6) && r.port == port);
    if open {
        Look::Passed
    } else {
        Look::NotYet(crate::tr!(
            "포트 {port}을(를) 듣는 것이 없음",
            "nothing listens on port {port}"
        ))
    }
}

/// `op` on the container `name`. By its id, as the Docker window does it: the
/// name is looked up, never given to docker, which would take the beginning
/// of an id for one too.
fn container(
    hands: &Hands,
    name: &str,
    op: crate::docker::Op,
    cancel: &AtomicBool,
    out: &Output,
) -> Went {
    let docker = &*hands.docker;
    let list = match crate::docker_run::fetch(docker, cancel) {
        Ok(list) => list,
        Err(e) => return Went::NotRun(e.message(docker.asked_program().as_deref())),
    };
    if cancel.load(Ordering::Relaxed) {
        return Went::NotRun(crate::session::cancelled_msg().into());
    }
    // (a linked one has several names)
    let is_it = |c: &&crate::docker::Container| c.name.split(',').any(|n| n.trim() == name);
    let Some(it) = list.containers.iter().find(is_it) else {
        // (without the name: a value may be in it, and this is written down)
        let why = t(
            "그 이름의 컨테이너가 없음",
            "there is no container of that name",
        );
        return Went::NotRun(why.into());
    };
    if !hands.session.is_alive() {
        return Went::NotRun(SessionError::Disconnected.message());
    }
    match crate::docker_run::run_op(docker, op, &it.id, cancel) {
        Ok(said) => {
            if !said.is_empty() {
                out.push(said.as_bytes());
            }
            Went::Done
        }
        Err(why) => Went::Failed(why),
    }
}

/// Do `what`, until `cancel` is set.
pub fn perform(what: &Do, hands: &Hands, cancel: &AtomicBool, out: &Output) -> Went {
    match what {
        Do::Copy { .. } | Do::Confirm(_) | Do::LogUnit { .. } | Do::LogPath(_) => Went::NotHere,
        Do::Docker { name, op } => container(hands, name, *op, cancel, out),
        Do::Sync { sync, known } => crate::recipe_sync::perform(sync, known, hands, cancel, out),
        Do::Run {
            command,
            place,
            timeout,
            env,
            secrets,
        } => {
            let ended = match place {
                Place::Local => here(command, env, secrets, hands, *timeout, cancel, out),
                Place::Remote => on_the_server(command, env, secrets, hands, *timeout, cancel, out),
            };
            match ended.map(|e| failure(e, *timeout)) {
                Ok(None) => Went::Done,
                Ok(Some(why)) => Went::Failed(why),
                Err(why) => Went::NotRun(why),
            }
        }
        Do::Service { unit, op, scope } => {
            if !hands.session.is_alive() {
                return Went::NotRun(SessionError::Disconnected.message());
            }
            let services = &*hands.services;
            match services_run::prepare(services, *op, *scope, unit, cancel) {
                Ok(Plan::Worker(argv)) => match services_run::carry_out(services, &argv, cancel) {
                    Ok(said) => {
                        if !said.is_empty() {
                            out.push(said.as_bytes());
                        }
                        Went::Done
                    }
                    Err(why) => Went::Failed(why),
                },
                // (it is a command for the server)
                Ok(Plan::Terminal(argv)) => match services.tty_argv(&argv) {
                    Ok(argv) => Went::Terminal(argv),
                    Err(why) => Went::NotRun(why),
                },
                Err(why) => Went::NotRun(why),
            }
        }
        Do::CheckCommand {
            command,
            timeout,
            every,
            env,
        } => check(*timeout, *every, cancel, |left| {
            let none = Secrets::default();
            looked(
                on_the_server(command, env, &none, hands, left, cancel, out),
                left,
            )
        }),
        Do::CheckUrl {
            url,
            timeout,
            every,
        } => check(*timeout, *every, cancel, |left| {
            let command = url_command(url, left.min(ONE_URL));
            match on_the_server(&command, &[], &Secrets::default(), hands, left, cancel, out) {
                Ok(Ended::Code {
                    code: Some(crate::services::MISSING_CODE),
                    ..
                }) => Look::Never(
                    t(
                        "서버에 curl도 wget도 없음",
                        "the server has neither curl nor wget",
                    )
                    .into(),
                ),
                ended => looked(ended, left),
            }
        }),
        Do::CheckPort {
            port,
            timeout,
            every,
        } => check(*timeout, *every, cancel, |left| {
            port_is_open(*port, hands, left, cancel)
        }),
    }
}

/// One question to an address waits this long at most.
const ONE_URL: Duration = Duration::from_secs(10);

#[cfg(test)]
#[path = "recipe_exec_tests.rs"]
mod tests;
